//! Compatibility declarations are not artifact authentication. The caller must
//! first bind the executable to the exact artifact it intends to authorize.
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RuntimeCompatibility {
    pub schema: String,
    pub component: String,
    pub release_version: String,
    pub contracts: Contracts,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Contracts {
    pub local_policy: String,
    pub sqlite_state: String,
    pub receipt_verification: String,
}

impl RuntimeCompatibility {
    pub(super) fn validate(&self) -> Result<(), String> {
        if self.schema != "warden.runtime-compatibility.v1" || self.component != "warden" {
            return Err("local_install_contract_incompatible".into());
        }
        Version::parse(&self.release_version)
            .map_err(|_| "local_install_release_version_invalid")?;
        for (actual, required) in [
            (&self.contracts.local_policy, "^1.0.0"),
            (&self.contracts.sqlite_state, "^2.0.0"),
            (&self.contracts.receipt_verification, "^1.0.0"),
        ] {
            let actual =
                Version::parse(actual).map_err(|_| "local_install_contract_incompatible")?;
            if !VersionReq::parse(required)
                .expect("compiled contract requirement")
                .matches(&actual)
            {
                return Err("local_install_contract_incompatible".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> RuntimeCompatibility {
        RuntimeCompatibility {
            schema: "warden.runtime-compatibility.v1".into(),
            component: "warden".into(),
            release_version: "0.1.0".into(),
            contracts: Contracts {
                local_policy: "1.0.0".into(),
                sqlite_state: "2.0.0".into(),
                receipt_verification: "1.0.0".into(),
            },
        }
    }

    #[test]
    fn release_identity_is_separate_from_interface_compatibility() {
        let mut candidate = manifest();
        candidate.release_version = "5.3.2".into();
        candidate.contracts.local_policy = "1.4.3".into();
        assert!(candidate.validate().is_ok());
        candidate.contracts.local_policy = "2.0.0".into();
        assert!(candidate.validate().is_err());
    }

    #[test]
    fn incompatible_storage_receipts_and_unstable_contracts_fail_closed() {
        for contract in ["1.9.9", "3.0.0", "2.0.0-rc.1", "garbage"] {
            let mut candidate = manifest();
            candidate.contracts.sqlite_state = contract.into();
            assert!(candidate.validate().is_err());
        }
        let mut candidate = manifest();
        candidate.contracts.receipt_verification = "2.0.0".into();
        assert!(candidate.validate().is_err());
        candidate = manifest();
        candidate.component = "different-service".into();
        assert!(candidate.validate().is_err());
        candidate = manifest();
        candidate.release_version = "latest".into();
        assert!(candidate.validate().is_err());
    }
}
