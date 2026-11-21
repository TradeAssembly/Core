//! Typed Paper submissions for an owner resolved through the configured identity port.
//! No caller-supplied identity, legacy submission, or Live mandate is accepted here.
use super::{
    v2::OrderPlanSource, BrokerOwnerIdentity, BrokerSubmissionDependencies,
    LocalBrokerSubmissionBoundary,
};
use crate::finance_authority::FinanceAuthorityPort;
use crate::ports::{
    broker_submission::{BrokerPreparedBinding, BrokerSubmissionPermit},
    *,
};
use std::sync::Arc;

pub struct AuthenticatedPaperPorts {
    pub storage: Arc<dyn StoragePort>,
    pub plugins: Arc<dyn PluginRegistryPort>,
    pub plugin_packages: Arc<dyn PluginPackagePort>,
    pub credentials: Arc<dyn CredentialPort>,
    pub capability_resolver: Arc<dyn CapabilityResolverPort>,
    pub clock: Arc<dyn ClockPort>,
    pub leases: Arc<dyn LeaseRepository>,
    pub identity: Arc<dyn IdentityPort>,
}

pub struct AuthenticatedPaperBrokerSubmissionBoundary {
    ports: AuthenticatedPaperPorts,
    authority: Arc<dyn FinanceAuthorityPort>,
}

impl AuthenticatedPaperBrokerSubmissionBoundary {
    pub fn new(ports: AuthenticatedPaperPorts, authority: Arc<dyn FinanceAuthorityPort>) -> Self {
        Self { ports, authority }
    }

    fn bound(&self, source: &OrderPlanSource) -> Result<LocalBrokerSubmissionBoundary, String> {
        let service = source.service();
        let owner = service
            .invocation_owner()
            .ok_or("broker_paper_owner_required")?;
        let (issuer, subject) = service
            .responsible_human_identity()
            .ok_or("broker_paper_human_required")?;
        if owner.issuer != issuer || owner.subject != subject {
            return Err("broker_paper_owner_mismatch".into());
        }
        // The source is an opaque, owning-service value, never plugin JSON.
        // V2 re-resolves this identity at validation and after C5/durability waits.
        // Recording an already-permitted response remains possible after expiry;
        // it cannot authorize a new effect and retains the original permit binding.
        let owner = BrokerOwnerIdentity {
            stable_identity_id: subject.into(),
            issuer: issuer.into(),
            subject: subject.into(),
            local_owner: None,
            identity: Some(self.ports.identity.clone()),
        };
        Ok(LocalBrokerSubmissionBoundary::new(
            BrokerSubmissionDependencies {
                storage: self.ports.storage.clone(),
                plugins: self.ports.plugins.clone(),
                plugin_packages: self.ports.plugin_packages.clone(),
                credentials: self.ports.credentials.clone(),
                capability_resolver: self.ports.capability_resolver.clone(),
                clock: self.ports.clock.clone(),
                leases: self.ports.leases.clone(),
                owner,
            },
            self.authority.clone(),
        ))
    }
}

impl BrokerSubmissionPort for AuthenticatedPaperBrokerSubmissionBoundary {
    fn verify_available(&self) -> Result<(), String> {
        self.authority.verify_broker_boundary()
    }
    fn admit(
        &self,
        _: &PluginOperationRequest,
        _: &SideEffectContext,
        _: &BrokerPreparedBinding,
    ) -> Result<BrokerSubmissionPermit, String> {
        Err("authenticated_paper_requires_typed_plan".into())
    }
    fn complete(
        &self,
        _: &BrokerSubmissionPermit,
        _: &PluginOperationResponse,
    ) -> Result<(), String> {
        Err("authenticated_paper_requires_typed_plan".into())
    }
    fn prepare_recovery_v2(
        &self,
        source: &OrderPlanSource,
        context: &SideEffectContext,
    ) -> Result<super::v2::RecoveryPlan, String> {
        self.bound(source)?.prepare_recovery_v2(source, context)
    }
    fn admit_v2(
        &self,
        request: &PluginOperationRequest,
        context: &SideEffectContext,
        prepared: &BrokerPreparedBinding,
        source: &OrderPlanSource,
    ) -> Result<BrokerSubmissionPermit, String> {
        self.bound(source)?
            .admit_v2(request, context, prepared, source)
    }
    fn revalidate_v2(
        &self,
        request: &PluginOperationRequest,
        context: &SideEffectContext,
        prepared: &BrokerPreparedBinding,
        permit: &BrokerSubmissionPermit,
        source: &OrderPlanSource,
    ) -> Result<(), String> {
        self.bound(source)?
            .revalidate_v2(request, context, prepared, permit, source)
    }
    fn complete_v2(
        &self,
        permit: &BrokerSubmissionPermit,
        response: &PluginOperationResponse,
        source: &OrderPlanSource,
    ) -> Result<(), String> {
        self.bound(source)?.complete_v2(permit, response, source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::local::system::LocalOidcIdentity;

    #[test]
    fn persisted_owner_is_rechecked_after_refresh_expiry_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("identity.db").to_str().unwrap().to_owned();
        let issuer = "https://identity.example.test/";
        let port = Arc::new(LocalOidcIdentity::new(&db, issuer, "studio-test").unwrap());
        let mut claims = IdentityClaims {
            issuer: issuer.into(),
            subject: "oidc:owner-a".into(),
            audience: vec!["studio-test".into()],
            assurance: Some("oidc_authorization_code_pkce".into()),
            expires_at_ms: 200,
        };
        let mut owner = BrokerOwnerIdentity {
            stable_identity_id: claims.subject.clone(),
            issuer: claims.issuer.clone(),
            subject: claims.subject.clone(),
            local_owner: None,
            identity: Some(port.clone()),
        };
        assert!(
            owner.verify_current(100).is_err(),
            "missing verified projection cannot admit"
        );
        port.store_verified_session(&owner.stable_identity_id, &claims)
            .unwrap();
        owner.verify_current(100).unwrap();
        assert!(
            owner.verify_current(200).is_err(),
            "expiry is checked again at the sink"
        );
        claims.expires_at_ms = 300;
        port.store_verified_session(&owner.stable_identity_id, &claims)
            .unwrap();
        owner.identity = Some(Arc::new(
            LocalOidcIdentity::new(&db, issuer, "studio-test").unwrap(),
        ));
        owner.verify_current(250).unwrap();
        claims.subject = "oidc:owner-b".into();
        port.store_verified_session(&owner.stable_identity_id, &claims)
            .unwrap();
        assert!(
            owner.verify_current(250).is_err(),
            "an alias cannot substitute a foreign subject"
        );
        claims.subject = owner.subject.clone();
        port.store_verified_session(&owner.stable_identity_id, &claims)
            .unwrap();
        owner.issuer = "https://foreign.example.test/".into();
        assert!(owner.verify_current(250).is_err());
        assert!(
            owner.local_owner.is_none(),
            "OIDC never creates an installation Live mandate owner"
        );
    }
}
