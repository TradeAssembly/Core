//! Optional loopback host research authority; no product or billing provider in Core.
use super::execution_capacity::{HostCapacityConfig, HostExecutionCapacity};
use crate::ports::{ObjectOwner, ResearchAdmissionKind, ResearchCapacityPort};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const SCHEMA: &str = "tradeassembly.host-research-capacity.v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostResearchCapacityConfig {
    pub url: String,
    pub credential_ref: String,
    pub fallback_maximum_batches: u64,
    pub fallback_maximum_studies: u64,
}

pub struct HostResearchCapacity {
    transport: HostExecutionCapacity,
    config: HostResearchCapacityConfig,
}

impl HostResearchCapacity {
    pub fn new(config: &HostResearchCapacityConfig) -> Result<Self, String> {
        Ok(Self {
            transport: HostExecutionCapacity::new(&HostCapacityConfig {
                url: config.url.clone(),
                credential_ref: config.credential_ref.clone(),
                // This transport is not installed as an execution-capacity policy.
                fallback_maximum: 0,
            })?,
            config: config.clone(),
        })
    }

    fn query(
        &self,
        owner: &ObjectOwner,
        kind: ResearchAdmissionKind,
    ) -> Result<Option<u64>, String> {
        let nonce: String = rand::random::<[u8; 32]>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let bytes = self.transport.request(&json!({
            "schemaVersion":SCHEMA,"owner":owner,"nonce":nonce,"kind":kind,
        }))?;
        decode(&bytes, owner, &nonce, kind)
    }
}

impl ResearchCapacityPort for HostResearchCapacity {
    fn maximum_starts(
        &self,
        owner: &ObjectOwner,
        kind: ResearchAdmissionKind,
    ) -> Result<Option<u64>, String> {
        // Outage, stale authority and malformed replies cannot grant extra starts.
        // Previously admitted work does not query the host again.
        Ok(self.query(owner, kind).unwrap_or(Some(match kind {
            ResearchAdmissionKind::VariantBatch => self.config.fallback_maximum_batches,
            ResearchAdmissionKind::RobustnessStudy => self.config.fallback_maximum_studies,
        })))
    }
}

fn decode(
    bytes: &[u8],
    owner: &ObjectOwner,
    nonce: &str,
    kind: ResearchAdmissionKind,
) -> Result<Option<u64>, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Decision {
        schema_version: String,
        owner: ObjectOwner,
        nonce: String,
        kind: ResearchAdmissionKind,
        maximum_starts: Value,
    }
    let raw: Value =
        serde_json::from_slice(bytes).map_err(|_| "research_capacity_response_invalid")?;
    // Missing is not the explicit null that authorizes unlimited starts.
    if raw.get("maximumStarts").is_none() {
        return Err("research_capacity_response_invalid".into());
    }
    let decision: Decision =
        serde_json::from_value(raw).map_err(|_| "research_capacity_response_invalid")?;
    if decision.schema_version != SCHEMA
        || decision.owner != *owner
        || decision.nonce != nonce
        || decision.kind != kind
    {
        return Err("research_capacity_response_binding_invalid".into());
    }
    if decision.maximum_starts.is_null() {
        return Ok(None);
    }
    decision
        .maximum_starts
        .as_u64()
        .map(Some)
        .ok_or_else(|| "research_capacity_response_invalid".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_research_reply_binds_owner_kind_nonce_and_explicit_allowance() {
        let owner = ObjectOwner {
            issuer: "issuer".into(),
            subject: "alice".into(),
            tenant_ref: "tenant".into(),
        };
        let mut value = json!({"schemaVersion":SCHEMA,"owner":owner,"nonce":"nonce", "kind":"variant_batch","maximumStarts":2});
        let read = |value: &Value| {
            decode(
                &serde_json::to_vec(value).unwrap(),
                &owner,
                "nonce",
                ResearchAdmissionKind::VariantBatch,
            )
        };
        assert_eq!(read(&value).unwrap(), Some(2));
        value["maximumStarts"] = Value::Null;
        assert_eq!(read(&value).unwrap(), None);
        value.as_object_mut().unwrap().remove("maximumStarts");
        assert!(read(&value).is_err());
        for limit in [json!(-1), json!(0.5), json!("unlimited"), json!({})] {
            value["maximumStarts"] = limit;
            assert!(read(&value).is_err());
        }
        value["maximumStarts"] = json!(2);
        for (field, replacement) in [
            ("kind", json!("robustness_study")),
            ("nonce", json!("old")),
            ("schemaVersion", json!("unknown")),
            (
                "owner",
                json!({"issuer":"issuer","subject":"bob","tenantRef":"tenant"}),
            ),
        ] {
            let mut changed = value.clone();
            changed[field] = replacement;
            assert!(read(&changed).is_err());
        }
    }

    #[test]
    fn research_policy_requires_explicit_fallbacks_and_is_absent_by_default() {
        assert!(crate::runtime_config::RuntimeConfig::local(":memory:")
            .research_capacity
            .is_none());
        let value = json!({"url":"http://127.0.0.1:4000/api/host/research-capacity", "credentialRef":"env://TEST_HOST_TOKEN"});
        assert!(serde_json::from_value::<HostResearchCapacityConfig>(value.clone()).is_err());
        let mut complete = value;
        complete["fallbackMaximumBatches"] = json!(2);
        complete["fallbackMaximumStudies"] = json!(1);
        assert!(serde_json::from_value::<HostResearchCapacityConfig>(complete).is_ok());
    }
    #[test]
    fn unavailable_host_uses_each_configured_fallback_without_granting_unlimited_starts() {
        use std::io::Write;
        let directory = tempfile::tempdir().unwrap();
        let mut credential = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        credential
            .write_all(b"fixture-private-research-capacity-credential")
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let policy = HostResearchCapacity::new(&HostResearchCapacityConfig {
            url: format!("http://{address}/research-capacity"),
            credential_ref: format!("file://{}", credential.path().display()),
            fallback_maximum_batches: 2,
            fallback_maximum_studies: 1,
        })
        .unwrap();
        let owner = ObjectOwner {
            issuer: "issuer".into(),
            subject: "alice".into(),
            tenant_ref: "tenant".into(),
        };
        assert_eq!(
            policy
                .maximum_starts(&owner, ResearchAdmissionKind::VariantBatch)
                .unwrap(),
            Some(2)
        );
        assert_eq!(
            policy
                .maximum_starts(&owner, ResearchAdmissionKind::RobustnessStudy)
                .unwrap(),
            Some(1)
        );
    }
}
