//! Optional local host capacity authority. Core knows no product or billing provider.
use crate::ports::{ExecutionCapacityPort, ObjectOwner};
use crate::runtime_config::{EnvSecretResolver, SecretResolver};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::time::Duration;

const SCHEMA: &str = "tradeassembly.host-execution-capacity.v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostCapacityConfig {
    pub url: String,
    pub credential_ref: String,
    pub fallback_maximum: u64,
}

pub struct HostExecutionCapacity {
    config: HostCapacityConfig,
    credential: String,
    client: Client,
}

impl HostExecutionCapacity {
    pub fn new(config: &HostCapacityConfig) -> Result<Self, String> {
        validate_endpoint(&config.url)?;
        let credential = EnvSecretResolver.resolve(&config.credential_ref)?;
        if credential.len() < 32 {
            return Err("execution_capacity_credential_invalid".into());
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(7))
            .build()
            .map_err(|_| "execution_capacity_client_unavailable")?;
        Ok(Self {
            config: config.clone(),
            credential,
            client,
        })
    }

    fn query(&self, owner: &ObjectOwner) -> Result<Option<u64>, String> {
        let nonce: String = rand::random::<[u8; 32]>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let bytes =
            self.request(&serde_json::json!({"schemaVersion":SCHEMA,"owner":owner,"nonce":nonce}))?;
        decode(&bytes, owner, &nonce)
    }

    pub(super) fn request(&self, body: &serde_json::Value) -> Result<Vec<u8>, String> {
        let response = self
            .client
            .post(&self.config.url)
            .bearer_auth(&self.credential)
            .json(body)
            .send()
            .map_err(|_| "execution_capacity_host_unavailable")?;
        if !response.status().is_success() {
            return Err("execution_capacity_host_unavailable".into());
        }
        let mut bytes = Vec::new();
        response
            .take(16_385)
            .read_to_end(&mut bytes)
            .map_err(|_| "execution_capacity_host_unavailable")?;
        if bytes.len() > 16_384 {
            return Err("execution_capacity_response_invalid".into());
        }
        Ok(bytes)
    }
}

impl ExecutionCapacityPort for HostExecutionCapacity {
    fn maximum_active_paper(&self, owner: &ObjectOwner) -> Result<Option<u64>, String> {
        // An unreachable, stale or malformed host never grants extra capacity.
        // This affects new starts only; existing supervision and Stop remain local.
        Ok(self
            .query(owner)
            .unwrap_or(Some(self.config.fallback_maximum)))
    }
}

fn validate_endpoint(value: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(value).map_err(|_| "execution_capacity_url_invalid")?;
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || url.port().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("execution_capacity_url_invalid".into());
    }
    Ok(())
}

fn decode(bytes: &[u8], owner: &ObjectOwner, nonce: &str) -> Result<Option<u64>, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Decision {
        schema_version: String,
        owner: ObjectOwner,
        nonce: String,
        // Missing must not deserialize as None (unrestricted).
        maximum_active_paper: serde_json::Value,
    }
    let raw: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "execution_capacity_response_invalid")?;
    if raw.get("maximumActivePaper").is_none() {
        return Err("execution_capacity_response_invalid".into());
    }
    let value: Decision =
        serde_json::from_value(raw).map_err(|_| "execution_capacity_response_invalid")?;
    if value.schema_version != SCHEMA || value.owner != *owner || value.nonce != nonce {
        return Err("execution_capacity_response_binding_invalid".into());
    }
    if value.maximum_active_paper.is_null() {
        return Ok(None);
    }
    value
        .maximum_active_paper
        .as_u64()
        .map(Some)
        .ok_or_else(|| "execution_capacity_response_invalid".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_capacity_requires_exact_owner_nonce_and_explicit_limit() {
        let owner = ObjectOwner {
            issuer: "issuer".into(),
            subject: "actor".into(),
            tenant_ref: "tenant".into(),
        };
        let mut value = serde_json::json!({"schemaVersion":SCHEMA,"owner":owner,"nonce":"one","maximumActivePaper":1});
        let parse = |v: &serde_json::Value| decode(&serde_json::to_vec(v).unwrap(), &owner, "one");
        assert_eq!(parse(&value).unwrap(), Some(1));
        value["maximumActivePaper"] = serde_json::Value::Null;
        assert_eq!(parse(&value).unwrap(), None);
        value.as_object_mut().unwrap().remove("maximumActivePaper");
        assert!(parse(&value).is_err());
        value["maximumActivePaper"] = serde_json::json!(-1);
        assert!(parse(&value).is_err());
        value["maximumActivePaper"] = serde_json::json!(1);
        value["nonce"] = serde_json::json!("previous");
        assert!(parse(&value).is_err());
        value["nonce"] = serde_json::json!("one");
        value["owner"]["tenantRef"] = serde_json::json!("foreign");
        assert!(parse(&value).is_err());
    }
    #[test]
    fn unavailable_host_retains_configured_capacity_and_standalone_has_no_policy() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let adapter = HostExecutionCapacity {
            config: HostCapacityConfig {
                url: format!("http://{address}/capacity"),
                credential_ref: "fixture".into(),
                fallback_maximum: 1,
            },
            credential: "fixture-private-host-credential-value".into(),
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(1))
                .build()
                .unwrap(),
        };
        let owner = ObjectOwner {
            issuer: "issuer".into(),
            subject: "actor".into(),
            tenant_ref: "tenant".into(),
        };
        assert_eq!(adapter.maximum_active_paper(&owner).unwrap(), Some(1));
        assert!(crate::runtime_config::RuntimeConfig::local(":memory:")
            .execution_capacity
            .is_none());
    }
    #[test]
    fn capacity_credentials_never_leave_explicit_loopback_endpoint() {
        assert!(validate_endpoint("http://127.0.0.1:1234/api/host/capacity").is_ok());
        for value in [
            "https://example.test:1234/",
            "http://localhost:1234/",
            "http://127.0.0.1/",
            "http://user@127.0.0.1:1234/",
            "http://127.0.0.1:1234/?token=x",
            "http://127.0.0.1:1234/#fragment",
        ] {
            assert!(validate_endpoint(value).is_err(), "{value}");
        }
    }
}
