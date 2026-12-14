//! Actual C5 transport proof. Does not yet prove agent/sandbox/broker dispatch.
use tradeassembly_runtime as runtime_crate;
#[path = "../common/controlled_warden.rs"]
mod controlled_warden;

use serde_json::json;
use tradeassembly_runtime::control_plane::{http_envelope, ControlPlaneCommandEnvelope};
use tradeassembly_runtime::finance_authority::{
    FinanceAuthorityPort, DECISION_NS, OUTCOME_NS, RECEIPT_NS,
};
use tradeassembly_runtime::local_owner_identity::LocalOwnerIdentity;
use tradeassembly_runtime::ports::{AuthorityContext, IdempotencyKey, SideEffectContext};
use tradeassembly_runtime::runtime_config::{RuntimeConfig, RuntimeConfigLayer};
use tradeassembly_runtime::service::TradeAssemblyService;

#[test]
#[ignore = "requires explicitly selected real F2_TEST_WARDEN_BINARY"]
fn real_c3_local_entitlement_override_is_bound_and_reopens() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap();
    let mut warden = controlled_warden::ControlledWarden::start(&path);
    let db = path.join("runtime.db");
    let layer = RuntimeConfigLayer {
        profile: Some("local".into()),
        database_path: Some(db.display().to_string()),
        artifact_root: Some(path.join("artifacts").display().to_string()),
        oidc_profile: Some("local_owner".into()),
        warden_sidecar_url: Some(format!("http://127.0.0.1:{}", warden.port)),
        warden_token_ref: Some(format!(
            "file://{}",
            path.join("warden/warden.token").display()
        )),
        ..Default::default()
    };
    let config =
        RuntimeConfig::resolve(Some(layer), Default::default(), Default::default()).unwrap();
    let local_owner = LocalOwnerIdentity::for_database(&db).unwrap();
    let open = || {
        let base = TradeAssemblyService::from_config_data_only(config.clone()).unwrap();
        let owner = base.for_authenticated_invocation(
            &local_owner.issuer,
            &local_owner.subject,
            None,
            None,
        );
        (base, owner)
    };
    let (base, owner) = open();
    let foreign =
        base.for_authenticated_invocation(&local_owner.issuer, "fixture-foreign-owner", None, None);
    let capability = "marketdata.bars";
    let request = json!({
        "pluginInstanceRef": "local-data",
        "capability": capability,
        "idempotencyKey": "scoped-entitlement-deny",
    });
    let deny_path = "/entitlements/overrides/deny";
    let resolve = |service: &TradeAssemblyService, instance: &str| {
        service
            .handle_http(
                "POST",
                "/plugins/capabilities/resolve",
                json!({
                    "pluginInstanceRef": instance, "capability": capability,
                    "mode": "paper", "assetClass": "crypto"
                }),
            )
            .body
    };
    let initial_local = resolve(&owner, "local-data");
    let initial_other = resolve(&owner, "sim");
    assert_eq!(initial_local["ok"], true, "{initial_local:#}");
    assert_eq!(initial_other["ok"], true, "{initial_other:#}");
    assert_eq!(
        foreign.handle_http("POST", deny_path, request.clone()).body["error"]["code"],
        "entitlement_override_not_found"
    );
    let blocked_global = owner.handle_http(
        "POST",
        "/entitlements/deny",
        json!({"capability": capability, "idempotencyKey": "refused-global-deny"}),
    );
    assert_eq!(
        blocked_global.body["error"]["code"],
        "entitlement_instance_scope_required"
    );
    let stored = owner.handle_http("POST", deny_path, request.clone());
    assert_eq!(stored.body["ok"], true, "{:#}", stored.body);
    let grant = &stored.body["grant"];
    let id = grant["grantId"].as_str().unwrap();
    let revoke_path = format!("/entitlements/{id}");
    assert_eq!(grant["pluginInstanceRef"], "local-data");
    assert_eq!(grant["scope"], "plugin_instance");
    assert_eq!(grant["effectiveState"], "active");
    assert_eq!(grant["revocable"], true);
    assert_eq!(
        owner.handle_http("POST", deny_path, request.clone()).body["grant"]["grantId"],
        id
    );
    assert_eq!(resolve(&owner, "local-data")["ok"], false);
    assert_eq!(resolve(&owner, "sim")["ok"], true);
    let command_id = id
        .strip_prefix("grant:local_instance_override:deny:")
        .unwrap();
    let runtime = base.runtime();
    let storage = runtime.storage.as_ref();
    let authority = storage.get_json(DECISION_NS, command_id).unwrap().unwrap();
    assert_eq!(authority["request"]["action"], "entitlement.manage");
    assert_eq!(authority["decision"]["decision"], "allow");
    assert!(storage.get_json(RECEIPT_NS, command_id).unwrap().is_some());
    assert!(storage.get_json(OUTCOME_NS, command_id).unwrap().is_some());

    for (source, scope) in [("hub", "host"), ("team", "team")] {
        let grant_id = format!("fixture-{source}-grant");
        let original = json!({
            "grantId": grant_id, "profile": "local_full", "source": source,
            "sourceType": source, "capability": capability, "effect": "allow",
            "state": "active", "scope": scope,
        });
        storage
            .put_json(
                "entitlement_grants",
                &grant_id,
                original.clone(),
                &SideEffectContext::new(
                    AuthorityContext::local_cli(),
                    IdempotencyKey::new(format!("fixture-{source}")).unwrap(),
                ),
            )
            .unwrap();
        let path = format!("/entitlements/{grant_id}");
        for caller in [&owner, &foreign, &base] {
            assert_eq!(
                caller.handle_http("DELETE", &path, json!({})).body["error"]["code"],
                "entitlement_override_not_found"
            );
        }
        assert_eq!(
            storage.get_json("entitlement_grants", &grant_id).unwrap(),
            Some(original)
        );
    }
    let listed = foreign.handle_http("GET", "/entitlements", json!({}));
    assert!(!listed.body["grants"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["grantId"] == id));
    let revoke = json!({"idempotencyKey": "scoped-entitlement-revoke"});
    assert_eq!(
        foreign
            .handle_http("DELETE", &revoke_path, revoke.clone())
            .body["error"]["code"],
        "entitlement_override_not_found"
    );
    drop(foreign);
    drop(owner);
    drop(base);

    let (base, reopened) = open();
    assert_eq!(resolve(&reopened, "local-data")["ok"], false);
    let revoked = reopened.handle_http("DELETE", &revoke_path, revoke.clone());
    assert_eq!(
        revoked.body["grant"]["effectiveState"], "revoked",
        "{:#}",
        revoked.body
    );
    assert_eq!(revoked.body["grant"]["revocable"], false);
    assert_eq!(
        reopened.handle_http("DELETE", &revoke_path, revoke).body["grant"]["revokedAt"],
        revoked.body["grant"]["revokedAt"]
    );
    assert_eq!(resolve(&reopened, "local-data")["ok"], true);

    let past = reopened.handle_http(
        "POST",
        deny_path,
        json!({
            "pluginInstanceRef": "local-data", "capability": capability,
            "expiresAt": "2000-01-01T00:00:00Z", "idempotencyKey": "past-expiry",
        }),
    );
    assert_eq!(past.body["error"]["code"], "entitlement_expiry_invalid");
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(2);
    let expiry = reopened.handle_http(
        "POST",
        deny_path,
        json!({
            "pluginInstanceRef": "local-data", "capability": capability,
            "expiresAt": expires_at.to_rfc3339(), "idempotencyKey": "natural-expiry",
        }),
    );
    assert_eq!(
        expiry.body["grant"]["effectiveState"], "active",
        "{:#}",
        expiry.body
    );
    assert_eq!(resolve(&reopened, "local-data")["ok"], false);
    let remaining = (expires_at - chrono::Utc::now())
        .to_std()
        .unwrap_or_default();
    std::thread::sleep(remaining + std::time::Duration::from_millis(25));
    drop(reopened);
    drop(base);
    let (_, reopened) = open();
    assert_eq!(resolve(&reopened, "local-data")["ok"], true);
    let grants = reopened.handle_http("GET", "/entitlements", json!({})).body;
    let observed = grants["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["grantId"] == expiry.body["grant"]["grantId"])
        .unwrap();
    assert_eq!(observed["effectiveState"], "expired");
    warden.assert_healthy();
}

#[test]
#[ignore = "requires explicitly selected real F2_TEST_WARDEN_BINARY"]
fn real_control_plane_retry_renews_receipt_identity_without_changing_effect() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let warden = controlled_warden::ControlledWarden::start(&root_path);
    let service = TradeAssemblyService::test_local(root_path.join("retry.db").to_string_lossy());
    let storage = service.runtime().storage.clone();
    let envelope = http_envelope(
        "test",
        "POST",
        "/product/strategy-execution-activations/activate",
        &json!({
            "strategyId": "strategy-retry",
            "idempotencyKey": "real-retry-effect",
            "accountMode": "paper"
        }),
    )
    .unwrap();
    assert_eq!(envelope.command_name, "execution.activate");
    let authority = &warden.authority;
    authority
        .prepare_command(storage.as_ref(), &envelope)
        .unwrap();
    let first_decision = storage
        .get_json(DECISION_NS, &envelope.command_id)
        .unwrap()
        .unwrap();
    let first_receipt = storage
        .get_json(RECEIPT_NS, &envelope.command_id)
        .unwrap()
        .unwrap();
    let first_request_id = first_decision["request"]["request_id"].clone();
    let first_attempt_key = first_decision["request"]["idempotency_key"].clone();
    let mut expired = first_decision.clone();
    expired["request"]["time_window"]["valid_until_epoch_ms"] = json!(1);
    expired["request"]["session_expires_at_epoch_ms"] = json!(1);
    storage
        .put_json(
            DECISION_NS,
            &envelope.command_id,
            expired,
            &SideEffectContext::new(envelope.authority.clone(), envelope.idempotency_key.clone()),
        )
        .unwrap();
    let mut attempt = storage
        .get_json("warden_authorization_attempts", &envelope.command_id)
        .unwrap()
        .unwrap();
    attempt["request"]["time_window"]["valid_until_epoch_ms"] = json!(1);
    attempt["request"]["session_expires_at_epoch_ms"] = json!(1);
    storage
        .put_json(
            "warden_authorization_attempts",
            &envelope.command_id,
            attempt,
            &SideEffectContext::new(envelope.authority.clone(), envelope.idempotency_key.clone()),
        )
        .unwrap();
    authority
        .prepare_command(storage.as_ref(), &envelope)
        .unwrap();
    let renewed = storage
        .get_json(DECISION_NS, &envelope.command_id)
        .unwrap()
        .unwrap();
    let renewed_receipt = storage
        .get_json(RECEIPT_NS, &envelope.command_id)
        .unwrap()
        .unwrap();
    assert_ne!(first_request_id, renewed["request"]["request_id"]);
    assert_ne!(first_attempt_key, renewed["request"]["idempotency_key"]);
    assert_ne!(
        first_receipt["receipt"]["receipt_id"],
        renewed_receipt["receipt"]["receipt_id"]
    );
    let effect_extension =
        "tradeassembly.control_plane.effect_idempotency.v1:effect_idempotency_key";
    assert_eq!(
        first_decision["request"]["context"]["extensions"][effect_extension]["value_digest"],
        renewed["request"]["context"]["extensions"][effect_extension]["value_digest"]
    );

    authority
        .prepare_command(storage.as_ref(), &envelope)
        .unwrap();
    assert_eq!(
        renewed_receipt,
        storage
            .get_json(RECEIPT_NS, &envelope.command_id)
            .unwrap()
            .unwrap()
    );
    assert!(storage
        .get_json(OUTCOME_NS, &envelope.command_id)
        .unwrap()
        .is_none());

    let mut transplanted = envelope.clone();
    transplanted.authority.actor = "foreign-actor".into();
    assert!(authority
        .prepare_command(storage.as_ref(), &transplanted)
        .is_err());
}

#[test]
#[ignore = "requires explicitly selected real F2_TEST_WARDEN_BINARY"]
fn real_c5_denies_then_allows_isolated_submission_and_records_outcome() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let mut warden = controlled_warden::ControlledWarden::start(&root_path);
    let service =
        TradeAssemblyService::test_local(root_path.join("test-runtime.db").to_string_lossy());
    let storage = service.runtime().storage.clone();
    let mut envelope = ControlPlaneCommandEnvelope {
        schema_version: "tradeassembly.control_plane.command.v1".into(),
        command_id: "controlled-denied".into(),
        correlation_id: "controlled-denied".into(),
        command_name: "order.submit.live".into(),
        command_group: "order".into(),
        source_interface: "broker_boundary".into(),
        target_object: Some("account://controlled/fixture".into()),
        side_effect_class: "live_order".into(),
        authority: AuthorityContext {
            actor: "controlled-fixture".into(),
            surface: "broker_boundary".into(),
            account_mode: "live".into(),
        },
        idempotency_key: IdempotencyKey::new("controlled-denied").unwrap(),
        idempotency_requirement: "required".into(),
        expected_sequence: None,
        evidence_refs: vec![],
        payload_hash: tradeassembly_runtime::spec::canonical_hash(&json!({"testOnly":true}))
            .unwrap(),
        payload_preview: json!({"testOnly":true}),
    };
    assert_eq!(
        warden
            .authority
            .prepare_broker_submission(storage.as_ref(), &envelope)
            .unwrap_err(),
        "denied:broker_submission_policy"
    );
    assert_eq!(
        storage
            .get_json(DECISION_NS, &envelope.command_id)
            .unwrap()
            .unwrap()["decision"]["decision"],
        "deny"
    );
    warden.allow_controlled_submission();
    envelope.command_id = "controlled-allowed".into();
    envelope.correlation_id = "controlled-allowed".into();
    envelope.idempotency_key = IdempotencyKey::new("controlled-allowed").unwrap();
    let admitted = warden
        .authority
        .prepare_broker_submission(storage.as_ref(), &envelope);
    assert!(
        admitted.is_ok(),
        "fixture authorization {admitted:?}; decision {:?}",
        storage
            .get_json(DECISION_NS, &envelope.command_id)
            .unwrap()
            .map(|value| value["decision"].clone())
    );
    let decision = storage
        .get_json(DECISION_NS, &envelope.command_id)
        .unwrap()
        .unwrap();
    assert_eq!(decision["decision"]["decision"], "allow");
    assert_eq!(
        decision["request"]["pep_id"],
        "pep-tradeassembly-broker-submission"
    );
    assert!(storage
        .get_json(RECEIPT_NS, &envelope.command_id)
        .unwrap()
        .is_some());
    warden
        .authority
        .complete_broker_submission(storage.as_ref(), &envelope, 202)
        .unwrap();
    assert!(storage
        .get_json(OUTCOME_NS, &envelope.command_id)
        .unwrap()
        .is_some());
    let mut altered = envelope.clone();
    altered.payload_hash.push_str("-changed");
    assert!(warden
        .authority
        .complete_broker_submission(storage.as_ref(), &altered, 202)
        .is_err());
}
