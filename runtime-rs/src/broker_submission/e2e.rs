//! Opt-in, real-process proof for the named-agent broker boundary.
//!
//! This deliberately lives behind an ignored test: it needs an explicitly
//! built Warden, controlled broker, and sandbox executable.

#[path = "../../tests/common/controlled_broker_package.rs"]
mod controlled_broker_package;
#[path = "../../tests/common/controlled_warden.rs"]
mod controlled_warden;

use crate as runtime_crate;
use crate::agent_runner::{
    self, AgentDeployment, AgentMcpExecutionCapability, AgentRun, AgentRuntimePort,
};
use crate::local_live_authorization::deployment_actor;
use crate::local_owner_identity::LocalOwnerIdentity;
use crate::ports::{
    AuthorityContext, IdempotencyKey, PluginOperationPort, PluginOperationRequest,
    PluginOperationResponse, PluginProcessSandboxPort, PluginSandboxRequest,
    SandboxedPluginProcess, SideEffectContext,
};
use crate::service::TradeAssemblyService;
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static SANDBOX_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[test]
#[ignore = "requires real Warden, controlled broker, and sandbox binaries"]
fn external_agent_real_activation_dispatches_once_without_scheduler() {
    run_external_activation(false, false, "live", true);
}

#[test]
#[ignore = "requires real Warden, controlled broker, and sandbox binaries"]
fn external_agent_real_activation_recovers_lost_response_without_resubmit() {
    run_external_activation(true, false, "live", true);
}

#[test]
#[ignore = "requires real Warden, controlled broker, and sandbox binaries"]
fn attached_agent_mcp_submits_once_through_real_warden() {
    run_external_activation(false, true, "live", true);
}

#[test]
#[ignore = "requires real Warden, controlled broker, and sandbox binaries"]
fn attached_agent_mcp_recovers_lost_response_without_resubmit() {
    run_external_activation(true, true, "live", true);
}

#[test]
#[ignore = "requires real Warden, controlled broker, and sandbox binaries"]
fn attached_agent_mcp_paper_submits_once_through_real_warden() {
    run_external_activation(false, true, "paper", true);
}

#[test]
#[ignore = "requires real Warden, controlled broker, and sandbox binaries"]
fn attached_agent_mcp_paper_recovers_lost_response_without_resubmit() {
    run_external_activation(true, true, "paper", true);
}

#[test]
#[ignore = "requires real Warden, controlled broker, and sandbox binaries"]
fn attached_agent_missing_order_grant_never_reaches_sink() {
    run_external_activation(false, true, "paper", false);
}

fn run_external_activation(lose_response: bool, via_mcp: bool, mode: &str, order_granted: bool) {
    assert!(mode == "live" || via_mcp);
    use crate::runtime_config::{RuntimeConfig, RuntimeConfigLayer};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let db = root.join("runtime.db");
    let mut warden = controlled_warden::ControlledWarden::start(&root);
    warden.allow_controlled_submission_for_mode(mode);
    let owner = LocalOwnerIdentity::for_database(&db).unwrap();
    let config = RuntimeConfig::resolve(
        Some(RuntimeConfigLayer {
            database_path: Some(db.display().to_string()),
            artifact_root: Some(root.join("artifacts").display().to_string()),
            oidc_profile: Some("local_owner".into()),
            warden_sidecar_url: Some(format!("http://127.0.0.1:{}", warden.port)),
            warden_token_ref: Some(format!(
                "file://{}",
                root.join("warden/warden.token").display()
            )),
            ..Default::default()
        }),
        Default::default(),
        Default::default(),
    )
    .unwrap();
    let service = TradeAssemblyService::from_config(config)
        .unwrap()
        .for_authenticated_invocation(&owner.issuer, &owner.subject, None, None);
    let package = controlled_broker_package::install_controlled_package_for_mode(
        &service,
        &root,
        &PathBuf::from(
            std::env::var_os("F2_TEST_CONTROLLED_BROKER_BINARY").expect("controlled broker"),
        ),
        mode,
    );
    let instance_ref = format!("mandate-{mode}");
    let account_ref = format!("account://{instance_ref}/controlled");
    let saved = service.handle_http(
        "POST",
        "/product/strategy-execution-configs/save",
        json!({
            "strategyId":"strat_local_btc_demo","orchestrator":"external_agent","mode":mode,
            "allowedSymbols":["BTC/USD","ETH/USD"],
            "providerRef":instance_ref,"accountRef":account_ref,
            "dataProviderRef":instance_ref,"dataAccountRef":account_ref,
            "legalReceiptRef":"receipt_external_test",
            "riskLimits":{"max_notional":10,"max_order_quantity":2}
        }),
    );
    assert_eq!(saved.status, 200, "{saved:#?}");
    let config = &saved.body["body"]["item"];
    let config_id = config["configId"].as_str().unwrap();
    let legal = crate::adapters::legal_receipts::tests::bound_fixture(
        crate::ports::LegalReceiptExpectation {
            receipt_ref: "receipt_external_test".into(),
            identity_issuer: owner.issuer.clone(),
            identity_subject: owner.subject.clone(),
            resource_ref: format!(
                "tradeassembly://strategies/{}",
                config["strategyId"].as_str().unwrap()
            ),
            resource_version_refs: vec![
                format!(
                    "tradeassembly://strategy-versions/{}",
                    config["strategyVersionId"].as_str().unwrap()
                ),
                config["strategySpecHash"].as_str().unwrap().into(),
            ],
            environment: config["legalEnvironment"].as_str().unwrap().into(),
        },
        service.runtime().clock.now_ms(),
    );
    let sandbox = Arc::new(ControlledSandbox::new(
        PathBuf::from(std::env::var_os("F2_TEST_SRT_CLI").unwrap())
            .canonicalize()
            .unwrap(),
        std::env::var_os("F2_TEST_NODE_BINARY").map(|p| PathBuf::from(p).canonicalize().unwrap()),
        &root.join("sandbox"),
    ));
    let deps = super::BrokerSubmissionDependencies {
        storage: service.runtime().storage.clone(),
        plugins: service.runtime().plugins.clone(),
        plugin_packages: service.runtime().plugin_packages.clone(),
        credentials: service.runtime().credentials.clone(),
        capability_resolver: service.runtime().capability_resolver.clone(),
        clock: service.runtime().clock.clone(),
        leases: service.runtime().leases.clone(),
        owner: owner.clone().into(),
    };
    let operations = Arc::new(
        crate::adapters::plugin_operations::LocalPluginOperations::with_external_host(
            deps.storage.clone(),
            deps.plugins.clone(),
            deps.credentials.clone(),
            deps.plugin_packages.clone(),
            deps.clock.clone(),
            sandbox.clone(),
        )
        .with_broker_boundary(Arc::new(super::LocalBrokerSubmissionBoundary::new(
            deps.clone(),
            Arc::new(warden.authority.clone()),
        ))),
    );
    let mut runtime = service.runtime().as_ref().clone();
    runtime.legal_receipts = Arc::new(legal.verifier.clone());
    runtime.plugin_operations = operations.clone();
    let service = service.with_test_runtime(runtime);
    let deployment = AgentDeployment {
        executor: agent_runner::AgentExecutor::ExternalClient,
        deployment_id: "external-fixture".into(),
        system_project_id: "system-1".into(),
        agent_definition_version_id: "agent-v1".into(),
        execution_config_version_id: config_id.into(),
        studio_tool_allowlist: if via_mcp && order_granted {
            vec![
                "tradeassembly.order.submit".into(),
                "tradeassembly.order.reconcile".into(),
            ]
        } else if via_mcp {
            vec!["tradeassembly.order.reconcile".into()]
        } else {
            vec!["tradeassembly.health".into()]
        },
        desired_state: "active".into(),
        interval_seconds: 60,
        cron_utc: None,
        mode: mode.into(),
        prompt: String::new(),
        workspace: String::new(),
        runtime_profile: "local-read-only".into(),
    };
    agent_runner::put_deployment(&service.runtime(), &deployment).unwrap();
    let issued = if mode == "live" {
        let issued=service.handle_http("POST","/product/live-mandates/issue",json!({"configId":config_id,"expiresAtMs":service.runtime().clock.now_ms()+600_000,"delegateDeploymentId":deployment.deployment_id,"idempotencyKey":"external-mandate"}));
        assert_eq!(issued.status, 201, "{issued:#?}");
        issued
    } else {
        crate::service::ServiceResponse::ok(json!({}))
    };
    let mut activation_request =
        json!({"configId":config_id,"idempotencyKey":"external-activation"});
    if mode == "live" {
        activation_request["localLiveMandateId"] = issued.body["mandate"]["mandateId"].clone();
    }
    let activated = service.handle_http(
        "POST",
        "/product/strategy-execution-activations/activate",
        activation_request,
    );
    assert_eq!(
        activated.status, 200,
        "code={} blockers={:?}",
        activated.body["error"]["code"], activated.body["error"]["details"]["blockedReasons"]
    );
    let activation_id = activated.body["body"]["activationId"].as_str().unwrap();
    let mut session = service
        .attach_external_agent_session(&deployment.deployment_id, activation_id, "external-attach")
        .unwrap();
    let verified = session.verified_context().unwrap();
    let run = service
        .runtime()
        .storage
        .get_json("execution_runs", &format!("run_{activation_id}"))
        .unwrap()
        .unwrap();
    let revision = service
        .runtime()
        .storage
        .get_json(
            "capability_graph_revisions",
            run["capabilityGraphRevisionId"].as_str().unwrap(),
        )
        .unwrap()
        .unwrap();
    if via_mcp {
        let selected = revision["graph"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["requirement"]["capability"] == format!("broker.order_submit.{mode}"))
            .expect("bound broker submit node");
        let agent_service = service.with_verified_agent_mcp_execution_context(verified);
        let args = json!({
            "activation_id": activation_id,
            "plugin_instance_ref": selected["selected"]["pluginInstanceRef"],
            "order": {"symbol":"BTC/USD","side":"buy","orderType":"market",
                "timeInForce":"gtc","clientOrderId":"external-mcp-order","quantity":"1"},
            "idempotency_key": "external-mcp-order"
        });
        if !order_granted {
            let denied = agent_service.call_mcp_tool("tradeassembly.order.submit", args);
            assert_eq!(
                denied["structuredContent"]["error"]["code"], "agent_mcp_tool_not_allowed",
                "{denied:#?}"
            );
            assert_no_controlled_orders(&package.install_root);
            session.close().unwrap();
            return;
        }
        for (caller, changed, expected) in [
            (&service, args.clone(), "agent_order_attachment_required"),
            (
                &agent_service,
                json!({"activation_id":"wrong-activation","plugin_instance_ref":instance_ref,
                    "order":args["order"],"idempotency_key":"wrong-activation"}),
                "agent_order_activation_mismatch",
            ),
            (
                &agent_service,
                json!({"activation_id":activation_id,"plugin_instance_ref":"wrong-instance",
                    "order":args["order"],"idempotency_key":"wrong-instance"}),
                "agent_order_binding_missing",
            ),
            (
                &agent_service,
                json!({"activation_id":activation_id,"plugin_instance_ref":instance_ref,
                    "order":{"symbol":"BTC/USD","side":"buy","orderType":"market",
                        "timeInForce":"gtc","clientOrderId":"excess-order","quantity":"3"},
                    "idempotency_key":"excess-order"}),
                "agent_order_submission_denied",
            ),
        ] {
            let denied = caller.call_mcp_tool("tradeassembly.order.submit", changed);
            assert_eq!(
                denied["structuredContent"]["error"]["code"], expected,
                "{denied:#?}"
            );
            assert_no_controlled_orders(&package.install_root);
        }
        if lose_response {
            std::fs::write(
                package
                    .install_root
                    .join(".f2-controlled-broker-lose-response"),
                b"fixture",
            )
            .unwrap();
        }
        let first = agent_service.call_mcp_tool("tradeassembly.order.submit", args.clone());
        let duplicate = agent_service.call_mcp_tool("tradeassembly.order.submit", args.clone());
        if lose_response {
            assert_eq!(first["isError"], true, "{first:#?}");
            assert_eq!(duplicate["isError"], true, "{duplicate:#?}");
            let recovered = agent_service.call_mcp_tool(
                "tradeassembly.order.reconcile",
                json!({"original_idempotency_key":"external-mcp-order",
                    "idempotency_key":"external-mcp-recovery"}),
            );
            assert_eq!(
                recovered["structuredContent"]["state"], "observed",
                "{recovered:#?}"
            );
            assert_eq!(
                recovered["structuredContent"]["receipt"]["payload"]["submissionCount"],
                1
            );
        } else {
            assert_eq!(
                first["structuredContent"]["status"], "submitted",
                "{first:#?}"
            );
            assert_eq!(first, duplicate);
            let mut conflict = args;
            conflict["order"]["quantity"] = json!("0.5");
            let rejected = agent_service.call_mcp_tool("tradeassembly.order.submit", conflict);
            assert_eq!(
                rejected["structuredContent"]["error"]["code"], "agent_order_idempotency_conflict",
                "{rejected:#?}"
            );
        }
        let sink = rusqlite::Connection::open_with_flags(
            package.install_root.join(".f2-controlled-broker.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let counts: (i64, i64) = sink
            .query_row("SELECT COUNT(*), SUM(submissions) FROM orders", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(counts, (1, 1));
        for namespace in ["scheduler_state", "execution_ticks"] {
            assert!(service
                .runtime()
                .storage
                .list_json(namespace)
                .unwrap()
                .is_empty());
        }
        session.close().unwrap();
        return;
    }
    let request = |requirement: &str, operation: &str, purpose: &str, input: Value| {
        let node = revision["graph"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["requirement"]["requirementId"] == requirement)
            .unwrap();
        let selected = &node["selected"];
        PluginOperationRequest {
            correlation_id: format!("external-{operation}"),
            plugin_instance_ref: selected["pluginInstanceRef"].as_str().unwrap().into(),
            plugin_ref: selected["pluginRef"].as_str().unwrap().into(),
            manifest_fingerprint: selected["manifestFingerprint"].as_str().unwrap().into(),
            operation_id: operation.into(),
            capability: node["requirement"]["capability"].as_str().unwrap().into(),
            capability_graph_revision_id: run["capabilityGraphRevisionId"].as_str().unwrap().into(),
            capability_graph_fingerprint: run["capabilityGraphFingerprint"]
                .as_str()
                .unwrap()
                .into(),
            strategy_id: run["strategyId"].as_str().unwrap().into(),
            strategy_version_id: run["strategyVersionId"].as_str().unwrap().into(),
            strategy_spec_hash: run["strategySpecHash"].as_str().unwrap().into(),
            activation_id: activation_id.into(),
            attempt_id: "external-attempt".into(),
            evaluation_tick_id: "external-evaluation".into(),
            mode: "live".into(),
            purpose: purpose.into(),
            account_ref: selected["accountRef"].as_str().map(str::to_owned),
            timeout_ms: 10_000,
            fencing_token: None,
            input,
            evidence_refs: vec![],
        }
    };
    let context = |key: &str| {
        SideEffectContext::new(
            AuthorityContext::local_cli(),
            IdempotencyKey::new(key).unwrap(),
        )
        .with_agent_execution(Some(&verified))
    };
    let quote = operations
        .invoke(
            &request(
                "execution.risk.quote",
                "marketdata.quote.read",
                "market_data_research",
                json!({"symbol":"BTC/USD"}),
            ),
            &context("external-quote"),
        )
        .unwrap();
    let order_node = revision["graph"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["requirement"]["capability"]
                .as_str()
                .unwrap_or("")
                .starts_with("broker.order_submit")
        })
        .unwrap();
    let mut order = request(
        order_node["requirement"]["requirementId"].as_str().unwrap(),
        "broker.live_order_submit",
        "live_order_submission",
        json!({"symbol":"BTC/USD","side":"buy","orderType":"market","timeInForce":"gtc","clientOrderId":"external-order","quantity":"1"}),
    );
    order.evidence_refs = quote.evidence_refs;
    super::load_current_state(&deps, &order, &context("external-order")).unwrap();
    let other_quote = operations
        .invoke(
            &request(
                "execution.risk.quote",
                "marketdata.quote.read",
                "market_data_research",
                json!({"symbol":"SPY"}),
            ),
            &context("external-other-quote"),
        )
        .unwrap();
    let mut outside_universe = order.clone();
    outside_universe.input["symbol"] = json!("SPY");
    outside_universe.evidence_refs = other_quote.evidence_refs;
    let denied = operations.invoke(&outside_universe, &context("external-outside-universe"));
    assert!(denied.is_err(), "out-of-config instrument was admitted");
    assert_eq!(sandbox.launches.load(Ordering::SeqCst), 2);
    if lose_response {
        std::fs::write(
            package
                .install_root
                .join(".f2-controlled-broker-lose-response"),
            b"fixture",
        )
        .unwrap();
        assert!(operations
            .invoke(&order, &context("external-order"))
            .is_err());
        assert!(operations
            .invoke(&order, &context("external-order"))
            .is_err());
        assert_eq!(sandbox.launches.load(Ordering::SeqCst), 3);
        session.close().unwrap();
        let revoked=service.handle_http("POST","/product/live-mandates/revoke",json!({"mandateId":issued.body["mandate"]["mandateId"],"idempotencyKey":"external-revoke"}));
        assert_eq!(revoked.status, 200);
        warden.stop();
        let body = json!({"originalIdempotencyKey":"external-order","recoveryIdempotencyKey":"external-recovery"});
        let recovered = service.handle_http("POST", "/orders/broker-recovery", body.clone());
        assert_eq!(
            recovered.status, 200,
            "code={}",
            recovered.body["error"]["code"]
        );
        assert_eq!(recovered.body["receipt"]["payload"]["submissionCount"], 1);
        let repeated = service.handle_http("POST", "/orders/broker-recovery", body);
        assert_eq!(repeated.status, 200);
        assert_eq!(sandbox.launches.load(Ordering::SeqCst), 4);
    } else {
        let first = operations
            .invoke(&order, &context("external-order"))
            .unwrap();
        let second = operations
            .invoke(&order, &context("external-order"))
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(sandbox.launches.load(Ordering::SeqCst), 3);
    }
    let sink = rusqlite::Connection::open_with_flags(
        package.install_root.join(".f2-controlled-broker.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let counts: (i64, i64) = sink
        .query_row("SELECT COUNT(*), SUM(submissions) FROM orders", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(counts, (1, 1));
    assert!(!service
        .runtime()
        .evidence
        .list(activation_id)
        .unwrap()
        .is_empty());
    for namespace in ["scheduler_state", "execution_ticks"] {
        assert!(service
            .runtime()
            .storage
            .list_json(namespace)
            .unwrap()
            .is_empty());
    }
    session.close().unwrap();
    drop(package);
}

fn assert_no_controlled_orders(install_root: &Path) {
    let path = install_root.join(".f2-controlled-broker.sqlite");
    if !path.exists() {
        return;
    }
    let sink =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let count: i64 = sink
        .query_row("SELECT COUNT(*) FROM orders", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0, "rejected order reached controlled broker");
}

struct ControlledSandbox {
    sandbox: PathBuf,
    node: Option<PathBuf>,
    settings_root: PathBuf,
    launches: AtomicU64,
}

impl ControlledSandbox {
    fn new(sandbox: PathBuf, node: Option<PathBuf>, settings_root: &Path) -> Self {
        std::fs::create_dir_all(settings_root).unwrap();
        Self {
            sandbox,
            node,
            settings_root: settings_root.to_owned(),
            launches: AtomicU64::new(0),
        }
    }
}

impl crate::ports::VersionedPort for ControlledSandbox {
    fn descriptors(&self) -> Vec<crate::ports::PortDescriptor> {
        vec![]
    }
}

impl PluginProcessSandboxPort for ControlledSandbox {
    fn spawn(&self, request: &PluginSandboxRequest) -> Result<SandboxedPluginProcess, String> {
        assert!(
            request.allowed_domains.is_empty(),
            "controlled fixture must not receive network access"
        );
        let root = request
            .install_root
            .canonicalize()
            .map_err(|_| "fixture root invalid")?;
        let executable = request
            .executable
            .canonicalize()
            .map_err(|_| "fixture executable invalid")?;
        assert!(executable.starts_with(&root));
        let settings_path = self.settings_root.join(format!(
            "controlled-sandbox-{}-{}.json",
            std::process::id(),
            SANDBOX_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let denied_reads: Vec<String> = std::env::var("HOME").into_iter().collect();
        let settings = json!({
            "network": {"allowedDomains": [], "deniedDomains": [], "strictAllowlist": true, "allowUnixSockets": [], "allowLocalBinding": false},
            "filesystem": {"denyRead": denied_reads, "allowRead": [root], "allowWrite": [root], "denyWrite": []},
            "enableWeakerNestedSandbox": false, "enableWeakerNetworkIsolation": false, "allowAppleEvents": false
        });
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&settings_path)
            .map_err(|_| "sandbox settings unavailable")?;
        file.write_all(serde_json::to_string(&settings).unwrap().as_bytes())
            .map_err(|_| "sandbox settings unavailable")?;
        file.flush().map_err(|_| "sandbox settings unavailable")?;
        let mut command = if self.sandbox.extension().and_then(|ext| ext.to_str()) == Some("js") {
            let mut cmd = Command::new(
                self.node
                    .as_ref()
                    .expect("F2_TEST_NODE_BINARY required for JS sandbox wrapper"),
            );
            cmd.arg(&self.sandbox);
            cmd
        } else {
            Command::new(&self.sandbox)
        };
        command
            .args(["--settings", settings_path.to_str().unwrap()])
            .arg(&executable)
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/local/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        self.launches.fetch_add(1, Ordering::SeqCst);
        match command.spawn() {
            Ok(child) => Ok(SandboxedPluginProcess::new(child, Some(settings_path))),
            Err(_) => {
                let _ = std::fs::remove_file(settings_path);
                Err("sandbox process unavailable".into())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    Accepted,
    LostResponse,
    RestartRecovery,
    AgentRecovery,
    GenericAccepted,
    GenericMissingActor,
    MissingActor,
    Paused,
    StoppedAgent,
    WrongAccount,
    ExcessQuantity,
    MissingPrice,
    WardenDenied,
    WardenOutage,
    PreEffectStorageFailure,
    ReceiptStorageFailure,
    RevokedMandate,
    ExpiredMandate,
    InvalidQuantity,
    ExcessNotional,
    StalePrice,
    ChangedConfig,
    ChangedPackage,
    ChangedCredential,
    ReplacedLease,
}

struct NamedAgent {
    scenario: Scenario,
    runtime: TradeAssemblyService,
    operations: Arc<dyn PluginOperationPort>,
    quote_request: PluginOperationRequest,
    order_request: PluginOperationRequest,
    quote: Mutex<Option<PluginOperationResponse>>,
    order: Mutex<Option<PluginOperationResponse>>,
    captured_agent: Mutex<Option<agent_runner::VerifiedAgentMcpExecutionContext>>,
    deps: super::BrokerSubmissionDependencies,
}

impl AgentRuntimePort for NamedAgent {
    fn start_or_resume(&self, run: &AgentRun, _: &Value) -> Result<Option<String>, String> {
        Ok(Some(format!("controlled-session:{}", run.run_id)))
    }

    fn start_or_resume_with_mcp_execution_context(
        &self,
        run: &AgentRun,
        _: &Value,
        capability: &AgentMcpExecutionCapability,
    ) -> Result<Option<String>, String> {
        let verified = capability.verified_context(&self.runtime.runtime())?;
        *self.captured_agent.lock().unwrap() = Some(verified.clone());
        let context = SideEffectContext::new(
            AuthorityContext::local_cli(),
            IdempotencyKey::new("fixture-quote").unwrap(),
        )
        .with_agent_execution(Some(&verified));
        let quote_response = self.operations.invoke(&self.quote_request, &context)?;
        *self.quote.lock().unwrap() = Some(quote_response.clone());
        let mut order = self.order_request.clone();
        order.evidence_refs = quote_response.evidence_refs.clone();
        let mut order_context = SideEffectContext::new(
            context.authority.clone(),
            IdempotencyKey::new("fixture-order").unwrap(),
        )
        .with_agent_execution(Some(&verified));
        match self.scenario {
            Scenario::MissingActor => order_context = order_context.with_agent_execution(None),
            Scenario::StoppedAgent => {
                agent_runner::set_desired_state(
                    &self.runtime.runtime(),
                    "fixture-agent",
                    "stopped",
                )?;
            }
            Scenario::Paused => self.runtime.runtime().storage.put_json(
                "execution_controls",
                "fixture-activation",
                json!({"pauseEntries":"paused"}),
                &context,
            )?,
            Scenario::WrongAccount => order.account_ref = Some("account://wrong/fixture".into()),
            Scenario::ExcessQuantity => order.input["quantity"] = json!("3"),
            Scenario::MissingPrice => order.evidence_refs.clear(),
            Scenario::InvalidQuantity => order.input["quantity"] = json!("0"),
            Scenario::ChangedConfig => {
                let run = self
                    .deps
                    .storage
                    .get_json("execution_runs", "run_fixture-activation")?
                    .unwrap();
                let id = run["configId"].as_str().unwrap();
                let mut config = self
                    .deps
                    .storage
                    .get_json("execution_configs", id)?
                    .unwrap();
                config["riskLimits"]["max_notional"] = json!(11);
                self.deps
                    .storage
                    .put_json("execution_configs", id, config, &context)?;
            }
            Scenario::ChangedPackage | Scenario::ChangedCredential => {
                let mut instance = self
                    .deps
                    .storage
                    .get_json("plugin_instances_v2", "mandate-live")?
                    .unwrap();
                if self.scenario == Scenario::ChangedPackage {
                    instance["activePackageSha256"] = json!("unavailable-package");
                } else {
                    instance["credentialRevision"] =
                        json!(instance["credentialRevision"].as_u64().unwrap_or(0) + 1);
                }
                self.deps.storage.put_json(
                    "plugin_instances_v2",
                    "mandate-live",
                    instance,
                    &context,
                )?;
            }
            Scenario::ReplacedLease => {
                let lease = verified.current_lease(
                    self.deps.storage.as_ref(),
                    self.deps.clock.as_ref(),
                    self.deps.leases.as_ref(),
                )?;
                self.deps.leases.release(&lease)?;
                let replacement = self
                    .deps
                    .leases
                    .acquire(
                        &lease.resource,
                        &lease.owner,
                        self.deps.clock.now_ms(),
                        600_000,
                    )?
                    .unwrap();
                assert!(replacement.fencing_token > lease.fencing_token);
            }
            Scenario::StalePrice => {
                let mut receipt = self
                    .runtime
                    .runtime()
                    .storage
                    .get_json("plugin_operation_receipts", "fixture-quote")?
                    .unwrap();
                receipt["payload"]["quote"]["timestamp"] = json!("2000-01-01T00:00:00Z");
                self.runtime.runtime().storage.put_json(
                    "plugin_operation_receipts",
                    "fixture-quote",
                    receipt,
                    &context,
                )?;
            }
            Scenario::RevokedMandate | Scenario::ExpiredMandate => {
                let run = self
                    .runtime
                    .runtime()
                    .storage
                    .get_json("execution_runs", "run_fixture-activation")?
                    .unwrap();
                let id = run["localLiveAuthority"]["mandateId"].as_str().unwrap();
                if self.scenario == Scenario::RevokedMandate {
                    let revoked = self.runtime.handle_http(
                        "POST",
                        "/product/live-mandates/revoke",
                        json!({"mandateId":id,"idempotencyKey":"before-submit-revoke"}),
                    );
                    assert_eq!(revoked.status, 200, "{revoked:#?}");
                } else {
                    let expires = self
                        .runtime
                        .runtime()
                        .storage
                        .get_json("local_live_mandates", id)?
                        .unwrap()["expiresAtMs"]
                        .as_i64()
                        .unwrap();
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
                    while self.runtime.runtime().clock.now_ms() <= expires {
                        assert!(std::time::Instant::now() < deadline, "bounded expiry wait");
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                }
                let error = super::load_current_state(&self.deps, &order, &order_context)
                    .unwrap_err()
                    .to_lowercase();
                assert!(
                    error.contains(if self.scenario == Scenario::RevokedMandate {
                        "revoked"
                    } else {
                        "expired"
                    }),
                    "{error}"
                );
            }
            Scenario::Accepted
            | Scenario::LostResponse
            | Scenario::RestartRecovery
            | Scenario::AgentRecovery
            | Scenario::GenericAccepted
            | Scenario::GenericMissingActor
            | Scenario::WardenOutage
            | Scenario::PreEffectStorageFailure
            | Scenario::ReceiptStorageFailure
            | Scenario::ExcessNotional
            | Scenario::WardenDenied => {}
        }
        if matches!(
            self.scenario,
            Scenario::GenericAccepted | Scenario::GenericMissingActor
        ) {
            let mut runtime = self.runtime.runtime().as_ref().clone();
            runtime.plugin_operations = self.operations.clone();
            let mut service = TradeAssemblyService::from_runtime(self.runtime.db(), runtime);
            if self.scenario == Scenario::GenericAccepted {
                service = service.with_verified_agent_mcp_execution_context(verified);
            }
            let mut body = serde_json::to_value(&order).unwrap();
            body["idempotencyKey"] = json!("fixture-order");
            body["instrumentFamily"] = json!("crypto_spot");
            let response = service.handle_http(
                "POST",
                "/plugins/instances/mandate-live/operations/broker.live_order_submit:invoke",
                body,
            );
            if self.scenario == Scenario::GenericAccepted {
                assert_eq!(response.status, 200, "{response:#?}");
                *self.order.lock().unwrap() =
                    Some(serde_json::from_value(response.body["response"].clone()).unwrap());
            } else {
                assert_eq!(response.status, 400, "{response:#?}");
            }
            return Ok(Some(format!("controlled-session:{}", run.run_id)));
        }
        if matches!(
            self.scenario,
            Scenario::LostResponse
                | Scenario::RestartRecovery
                | Scenario::AgentRecovery
                | Scenario::ReceiptStorageFailure
        ) {
            for _ in 0..2 {
                assert_eq!(
                    self.operations.invoke(&order, &order_context).unwrap_err(),
                    "plugin_order_reconciliation_required"
                );
            }
            if self.scenario == Scenario::AgentRecovery {
                let intent = self
                    .runtime
                    .runtime()
                    .storage
                    .list_json("broker_order_intents")?
                    .pop()
                    .unwrap()
                    .1;
                let revoked = self.runtime.handle_http(
                    "POST",
                    "/product/live-mandates/revoke",
                    json!({"mandateId":intent["mandateId"],"idempotencyKey":"active-agent-revoke"}),
                );
                assert_eq!(revoked.status, 200, "{revoked:#?}");
                let mut runtime = self.runtime.runtime().as_ref().clone();
                runtime.plugin_operations = self.operations.clone();
                let service = TradeAssemblyService::from_runtime(self.runtime.db(), runtime)
                    .with_verified_agent_mcp_execution_context(verified);
                let recovered = service.handle_http("POST","/orders/broker-recovery",json!({"originalIdempotencyKey":"fixture-order","recoveryIdempotencyKey":"active-agent-recovery"}));
                assert_eq!(recovered.status, 200, "{recovered:#?}");
                *self.order.lock().unwrap() =
                    Some(serde_json::from_value(recovered.body["receipt"].clone()).unwrap());
            }
            return Ok(Some(format!("controlled-session:{}", run.run_id)));
        }
        if self.scenario != Scenario::Accepted {
            for _ in 0..2 {
                assert_eq!(
                    self.operations.invoke(&order, &order_context).unwrap_err(),
                    "plugin_order_submission_denied",
                    "{:?}",
                    self.scenario
                );
            }
            return Ok(Some(format!("controlled-session:{}", run.run_id)));
        }
        let (first, concurrent) = std::thread::scope(|scope| {
            let first = scope.spawn(|| self.operations.invoke(&order, &order_context));
            let concurrent = scope.spawn(|| self.operations.invoke(&order, &order_context));
            (first.join().unwrap(), concurrent.join().unwrap())
        });
        assert!(
            first.is_ok() || concurrent.is_ok(),
            "no accepted controlled submission"
        );
        let recovered = self.operations.invoke(&order, &order_context)?;
        for result in [first, concurrent] {
            match result {
                Ok(response) => assert_eq!(response, recovered),
                Err(error) => assert_eq!(error, "plugin_order_reconciliation_required"),
            }
        }
        *self.order.lock().unwrap() = Some(recovered);
        Ok(Some(format!("controlled-session:{}", run.run_id)))
    }
}

#[test]
#[ignore = "requires explicit F2_TEST_WARDEN_BINARY, F2_TEST_CONTROLLED_BROKER_BINARY, and F2_TEST_SRT_CLI"]
fn named_agent_real_plugin_quote_and_c5_order_are_duplicate_safe() {
    run_scenario(Scenario::Accepted);
}

#[test]
#[ignore = "requires explicit real Warden, controlled broker, and sandbox"]
fn owner_recovers_lost_response_after_stop_and_revocation_without_resubmit() {
    run_scenario(Scenario::LostResponse);
}

#[test]
#[ignore = "requires explicit real Warden, controlled broker, and sandbox"]
fn fresh_runtime_process_recovers_without_warden_or_original_agent_memory() {
    run_scenario(Scenario::RestartRecovery);
}

#[test]
#[ignore = "requires explicit real Warden, controlled broker, Node and SRT"]
fn current_agent_observes_after_mandate_revocation_but_expired_callback_cannot() {
    run_scenario(Scenario::AgentRecovery);
}

#[test]
#[ignore = "requires explicit real Warden, controlled broker, Node and SRT"]
fn generic_plugin_route_uses_the_same_real_broker_boundary() {
    run_scenario(Scenario::GenericAccepted);
}

#[test]
#[ignore = "requires explicit real Warden, controlled broker, Node and SRT"]
fn generic_plugin_route_cannot_use_copied_agent_or_scheduler_fields() {
    run_scenario(Scenario::GenericMissingActor);
}

#[test]
#[ignore = "requires explicit real Warden, controlled broker, Node and SRT"]
fn stopped_warden_fails_closed_before_broker_dispatch() {
    run_scenario(Scenario::WardenOutage);
}

#[test]
#[ignore = "requires explicit real Warden, controlled broker, Node and SRT"]
fn real_sqlite_intent_write_failure_prevents_dispatch() {
    run_scenario(Scenario::PreEffectStorageFailure);
}

#[test]
#[ignore = "requires explicit real Warden, controlled broker, Node and SRT"]
fn real_sqlite_receipt_write_failure_recovers_without_resubmission() {
    run_scenario(Scenario::ReceiptStorageFailure);
}

macro_rules! risk_authority_cases {
    ($($name:ident => $case:ident),* $(,)?) => {$(
        #[test]
        #[ignore = "requires explicit real Warden, controlled broker, Node and SRT"]
        fn $name() { run_scenario(Scenario::$case); }
    )*};
}
risk_authority_cases! {
    revoked_mandate_prevents_real_dispatch => RevokedMandate,
    expired_mandate_prevents_real_dispatch => ExpiredMandate,
    invalid_quantity_prevents_real_dispatch => InvalidQuantity,
    excess_notional_prevents_real_dispatch => ExcessNotional,
    stale_quote_prevents_real_dispatch => StalePrice,
    changed_config_prevents_real_dispatch => ChangedConfig,
    changed_package_prevents_real_dispatch => ChangedPackage,
    changed_credential_generation_prevents_real_dispatch => ChangedCredential,
    replaced_agent_lease_prevents_real_dispatch => ReplacedLease,
    stopped_agent_prevents_real_dispatch => StoppedAgent,
}

#[test]
fn restart_recovery_child() {
    let Some(db) = std::env::var_os("F2_RECOVERY_CHILD_DB") else {
        return;
    };
    let db = PathBuf::from(db);
    let handoff = std::env::var("F2_RECOVERY_CHILD_HANDOFF").expect("owned fixture handoff");
    let base =
        TradeAssemblyService::test_local_with_handoff(db.to_string_lossy(), handoff).unwrap();
    let owner = LocalOwnerIdentity::for_database(&db).unwrap();
    let root = db.parent().unwrap();
    let sandbox = Arc::new(ControlledSandbox::new(
        PathBuf::from(std::env::var_os("F2_TEST_SRT_CLI").unwrap())
            .canonicalize()
            .unwrap(),
        std::env::var_os("F2_TEST_NODE_BINARY").map(|p| PathBuf::from(p).canonicalize().unwrap()),
        &root.join("child-sandbox"),
    ));
    let mut runtime = base.runtime().as_ref().clone();
    runtime.plugin_operations = Arc::new(
        crate::adapters::plugin_operations::LocalPluginOperations::with_external_host(
            runtime.storage.clone(),
            runtime.plugins.clone(),
            runtime.credentials.clone(),
            runtime.plugin_packages.clone(),
            runtime.clock.clone(),
            sandbox.clone(),
        ),
    ); // Deliberately no broker admission boundary or running Warden.
    let service = TradeAssemblyService::from_runtime(db.to_string_lossy(), runtime)
        .for_authenticated_invocation(&owner.issuer, &owner.subject, None, None);
    assert!(service
        .runtime()
        .storage
        .get_json("plugin_operation_receipts", "fixture-order")
        .unwrap()
        .is_none());
    let result = service.handle_http("POST","/orders/broker-recovery",json!({"originalIdempotencyKey":"fixture-order","recoveryIdempotencyKey":"fixture-recovery"}));
    assert_eq!(result.status, 200, "{result:#?}");
    assert_eq!(result.body["receipt"]["payload"]["submissionCount"], 1);
    assert_eq!(sandbox.launches.load(Ordering::SeqCst), 1);
}

macro_rules! rejected_cases {
    ($($name:ident => $scenario:ident),* $(,)?) => { $(
        #[test]
        #[ignore = "requires real Warden, controlled broker, and sandbox environment inputs"]
        fn $name() { run_scenario(Scenario::$scenario); }
    )* };
}
rejected_cases! {
    missing_agent_authority_never_reaches_sink => MissingActor,
    paused_activation_never_reaches_sink => Paused,
    wrong_account_never_reaches_sink => WrongAccount,
    excess_quantity_never_reaches_sink => ExcessQuantity,
    missing_price_never_reaches_sink => MissingPrice,
    real_warden_denial_never_reaches_sink => WardenDenied,
}

fn run_scenario(scenario: Scenario) {
    for name in [
        "F2_TEST_WARDEN_BINARY",
        "F2_TEST_CONTROLLED_BROKER_BINARY",
        "F2_TEST_SRT_CLI",
    ] {
        assert!(std::env::var_os(name).is_some(), "{name} is required");
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let db = root.join("runtime.db");
    let base = TradeAssemblyService::test_local(db.to_string_lossy());
    let owner = LocalOwnerIdentity::for_database(&db).unwrap();
    let service = base.for_authenticated_invocation(&owner.issuer, &owner.subject, None, None);
    let mut warden = controlled_warden::ControlledWarden::start(&root);
    if scenario != Scenario::WardenDenied {
        warden.allow_controlled_submission();
    }
    let package = controlled_broker_package::install_controlled_package(
        &service,
        &root,
        &PathBuf::from(std::env::var_os("F2_TEST_CONTROLLED_BROKER_BINARY").unwrap()),
    );
    if matches!(
        scenario,
        Scenario::LostResponse | Scenario::RestartRecovery | Scenario::AgentRecovery
    ) {
        std::fs::write(
            package
                .install_root
                .join(".f2-controlled-broker-lose-response"),
            b"fixture",
        )
        .unwrap();
    }
    let saved = service.handle_http("POST", "/product/strategy-execution-configs/save", json!({"strategyId":"strat_local_btc_demo","mode":"live","providerRef":"mandate-live","accountRef":"account://mandate-live/controlled","dataProviderRef":"mandate-live","dataAccountRef":"account://mandate-live/controlled","riskLimits":{"max_notional":if scenario==Scenario::ExcessNotional {0.5} else {10.0},"max_order_quantity":2}}));
    assert_eq!(saved.status, 200, "{saved:#?}");
    let config_id = saved.body["body"]["item"]["configId"].as_str().unwrap();
    let deployment = AgentDeployment {
        executor: Default::default(),
        deployment_id: "fixture-agent".into(),
        system_project_id: "system-1".into(),
        agent_definition_version_id: "agent-v1".into(),
        execution_config_version_id: config_id.into(),
        studio_tool_allowlist: vec!["studio.deployment.inspect".into()],
        desired_state: "active".into(),
        interval_seconds: 60,
        cron_utc: None,
        mode: "live".into(),
        prompt: "controlled fixture".into(),
        workspace: root.display().to_string(),
        runtime_profile: "local-read-only".into(),
    };
    agent_runner::put_deployment(&service.runtime(), &deployment).unwrap();
    let issued = service.handle_http("POST", "/product/live-mandates/issue", json!({"configId":config_id,"expiresAtMs":service.runtime().clock.now_ms()+if scenario==Scenario::ExpiredMandate {6000} else {600_000},"delegateDeploymentId":deployment.deployment_id,"idempotencyKey":"fixture-mandate"}));
    assert_eq!(issued.status, 201, "{issued:#?}");
    let mut run = service
        .runtime()
        .storage
        .get_json("execution_configs", config_id)
        .unwrap()
        .unwrap();
    run["kind"] = json!("ExecutionRun");
    run["state"] = json!("active");
    run["activationId"] = json!("fixture-activation");
    run["correlationId"] = json!("fixture-run-correlation");
    let mandate = issued.body["mandate"].clone();
    run["localLiveAuthority"] = json!({"schemaVersion":"tradeassembly.local_live_activation_authority.v1","mandateId":mandate["mandateId"],"mandateDigest":mandate["digest"],"actor":deployment_actor(&owner.stable_identity_id, &deployment.deployment_id, &agent_runner::deployment_binding_digest(&deployment))});
    let context = SideEffectContext::new(
        AuthorityContext::local_cli(),
        IdempotencyKey::new("fixture-state").unwrap(),
    );
    for (namespace, key) in [
        ("execution_runs", "run_fixture-activation"),
        ("execution_activations", "fixture-activation"),
    ] {
        service
            .runtime()
            .storage
            .put_json(namespace, key, run.clone(), &context)
            .unwrap();
    }
    service.runtime().storage.put_json("execution_controls", "fixture-activation", json!({"activationId":"fixture-activation","pauseEntries":"available","stop":"available","emergencyStop":"available","newEntriesPaused":false}), &context).unwrap();
    service
        .runtime()
        .storage
        .put_json(
            "execution_reconciliation",
            "fixture-activation",
            json!({"activationId":"fixture-activation","state":"clear","newEntriesPaused":false}),
            &context,
        )
        .unwrap();
    let revision = service
        .runtime()
        .storage
        .get_json(
            "capability_graph_revisions",
            run["capabilityGraphRevisionId"].as_str().unwrap(),
        )
        .unwrap()
        .unwrap();
    let nodes = revision["graph"]["nodes"].as_array().unwrap();
    let quote_node = nodes
        .iter()
        .find(|n| n["requirement"]["requirementId"] == "execution.risk.quote")
        .expect("live execution quote requirement");
    let order_node = nodes
        .iter()
        .find(|n| {
            n["selected"].is_object()
                && n["requirement"]["capability"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("broker.order_submit")
        })
        .expect("live order requirement");
    let make_request = |node: &Value,
                        operation: &str,
                        capability: &str,
                        purpose: &str,
                        correlation: &str,
                        input: Value|
     -> PluginOperationRequest {
        let selected = &node["selected"];
        PluginOperationRequest {
            correlation_id: correlation.into(),
            plugin_instance_ref: selected["pluginInstanceRef"].as_str().unwrap().into(),
            plugin_ref: selected["pluginRef"].as_str().unwrap().into(),
            manifest_fingerprint: selected["manifestFingerprint"].as_str().unwrap().into(),
            operation_id: operation.into(),
            capability: capability.into(),
            capability_graph_revision_id: run["capabilityGraphRevisionId"].as_str().unwrap().into(),
            capability_graph_fingerprint: run["capabilityGraphFingerprint"]
                .as_str()
                .unwrap()
                .into(),
            strategy_id: run["strategyId"].as_str().unwrap().into(),
            strategy_version_id: run["strategyVersionId"].as_str().unwrap().into(),
            strategy_spec_hash: run["strategySpecHash"].as_str().unwrap().into(),
            activation_id: "fixture-activation".into(),
            attempt_id: "fixture-agent-attempt".into(),
            evaluation_tick_id: "fixture-agent-tick".into(),
            mode: "live".into(),
            purpose: purpose.into(),
            account_ref: selected["accountRef"].as_str().map(str::to_owned),
            timeout_ms: 10_000,
            fencing_token: None,
            input,
            evidence_refs: vec![],
        }
    };
    let quote_request = make_request(
        quote_node,
        "marketdata.quote.read",
        quote_node["requirement"]["capability"].as_str().unwrap(),
        "market_data_research",
        "fixture-quote-correlation",
        json!({"symbol":"BTC/USD"}),
    );
    let order_request = make_request(
        order_node,
        "broker.live_order_submit",
        order_node["requirement"]["capability"].as_str().unwrap(),
        "live_order_submission",
        "fixture-order-correlation",
        json!({"symbol":"BTC/USD","side":"buy","orderType":"market","timeInForce":"gtc","clientOrderId":"fixture-order","quantity":"1"}),
    );
    let sandbox = Arc::new(ControlledSandbox::new(
        PathBuf::from(std::env::var_os("F2_TEST_SRT_CLI").unwrap())
            .canonicalize()
            .unwrap(),
        std::env::var_os("F2_TEST_NODE_BINARY").map(|p| PathBuf::from(p).canonicalize().unwrap()),
        &root.join("sandbox"),
    ));
    let deps = super::BrokerSubmissionDependencies {
        storage: service.runtime().storage.clone(),
        plugins: service.runtime().plugins.clone(),
        plugin_packages: service.runtime().plugin_packages.clone(),
        credentials: service.runtime().credentials.clone(),
        capability_resolver: service.runtime().capability_resolver.clone(),
        clock: service.runtime().clock.clone(),
        leases: service.runtime().leases.clone(),
        owner: owner.clone().into(),
    };
    let boundary =
        super::LocalBrokerSubmissionBoundary::new(deps.clone(), Arc::new(warden.authority.clone()));
    let operations = Arc::new(
        crate::adapters::plugin_operations::LocalPluginOperations::with_external_host(
            service.runtime().storage.clone(),
            service.runtime().plugins.clone(),
            service.runtime().credentials.clone(),
            service.runtime().plugin_packages.clone(),
            service.runtime().clock.clone(),
            sandbox.clone(),
        )
        .with_broker_boundary(Arc::new(boundary)),
    );
    if scenario == Scenario::WardenOutage {
        warden.stop();
    }
    if matches!(
        scenario,
        Scenario::PreEffectStorageFailure | Scenario::ReceiptStorageFailure
    ) {
        let connection = rusqlite::Connection::open(&db).unwrap();
        let sql = if scenario == Scenario::PreEffectStorageFailure {
            "CREATE TRIGGER f2_storage_fault BEFORE INSERT ON tradeassembly_kv WHEN NEW.namespace='broker_order_intents' BEGIN SELECT RAISE(ABORT,'controlled storage failure'); END;"
        } else {
            "CREATE TRIGGER f2_storage_fault BEFORE INSERT ON tradeassembly_kv WHEN NEW.namespace='plugin_operation_receipts' AND NEW.item_key='fixture-order' BEGIN SELECT RAISE(ABORT,'controlled storage failure'); END;"
        };
        connection.execute_batch(sql).unwrap();
    }
    let adapter = NamedAgent {
        scenario,
        runtime: service.clone(),
        operations: operations.clone(),
        quote_request,
        order_request,
        quote: Mutex::new(None),
        order: Mutex::new(None),
        captured_agent: Mutex::new(None),
        deps,
    };
    let result = agent_runner::supervise_once(
        &service.runtime(),
        "fixture-runner",
        service.runtime().clock.now_ms(),
        &adapter,
    )
    .unwrap();
    assert_eq!(
        result[0]["outcome"],
        if scenario == Scenario::ReplacedLease {
            "pending_reconcile"
        } else {
            "completed"
        },
        "{result:#?}"
    );
    if scenario == Scenario::ReplacedLease {
        assert_eq!(result[0]["errorCode"], "agent_run_pending_reconcile");
    }
    if scenario == Scenario::AgentRecovery {
        let launches = sandbox.launches.load(Ordering::SeqCst);
        assert_eq!(launches, 3);
        let mut runtime = service.runtime().as_ref().clone();
        runtime.plugin_operations = operations.clone();
        let expired = TradeAssemblyService::from_runtime(db.to_string_lossy(), runtime)
            .with_verified_agent_mcp_execution_context(
                adapter.captured_agent.lock().unwrap().clone().unwrap(),
            );
        assert_eq!(expired.handle_http("POST","/orders/broker-recovery",json!({"originalIdempotencyKey":"fixture-order","recoveryIdempotencyKey":"expired-agent"})).status,403);
        assert_eq!(sandbox.launches.load(Ordering::SeqCst), launches);
    }
    if scenario == Scenario::ReceiptStorageFailure {
        assert!(service
            .runtime()
            .storage
            .get_json("plugin_operation_receipts", "fixture-order")
            .unwrap()
            .is_none());
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch("DROP TRIGGER f2_storage_fault;")
            .unwrap();
    }
    if matches!(
        scenario,
        Scenario::LostResponse | Scenario::RestartRecovery | Scenario::ReceiptStorageFailure
    ) {
        agent_runner::set_desired_state(&service.runtime(), "fixture-agent", "stopped").unwrap();
        let revoked = service.handle_http(
            "POST",
            "/product/live-mandates/revoke",
            json!({"mandateId":mandate["mandateId"],"idempotencyKey":"fixture-revoke"}),
        );
        assert_eq!(revoked.status, 200, "{revoked:#?}");
        service
            .runtime()
            .storage
            .put_json(
                "execution_controls",
                "fixture-activation",
                json!({"stopRequested":true}),
                &context,
            )
            .unwrap();
        let mut recovery_runtime = service.runtime().as_ref().clone();
        recovery_runtime.plugin_operations = operations.clone();
        let recovery_service =
            TradeAssemblyService::from_runtime(db.to_string_lossy(), recovery_runtime)
                .for_authenticated_invocation(&owner.issuer, &owner.subject, None, None);
        let recovery_body = json!({"originalIdempotencyKey":"fixture-order","recoveryIdempotencyKey":"fixture-recovery"});
        let launches_before = sandbox.launches.load(Ordering::SeqCst);
        let wrong_owner =
            recovery_service.for_authenticated_invocation(&owner.issuer, "wrong-owner", None, None);
        assert_eq!(
            wrong_owner
                .handle_http("POST", "/orders/broker-recovery", recovery_body.clone())
                .status,
            403
        );
        let mut injected = recovery_body.clone();
        injected["accountRef"] = json!("account://wrong");
        assert_eq!(
            recovery_service
                .handle_http("POST", "/orders/broker-recovery", injected)
                .status,
            400
        );
        // Deliberately corrupt only disposable fixture storage, then restore it.
        // Every denied binding must fail before any actual sandbox subprocess.
        for (namespace, key, field, replacement) in [
            ("execution_configs", config_id, "strategyId", json!("wrong")),
            (
                "plugin_instances_v2",
                "mandate-live",
                "accountRef",
                json!("account://wrong"),
            ),
            (
                "plugin_instances_v2",
                "mandate-live",
                "credentialRef",
                json!("credential://wrong"),
            ),
            (
                "plugin_instances_v2",
                "mandate-live",
                "activePackageSha256",
                json!("wrong"),
            ),
            (
                "plugin_operation_prepared_bindings",
                "fixture-order",
                "credentialGeneration",
                json!(999),
            ),
            (
                "plugin_broker_dispatch_claims",
                "fixture-order",
                "requestHash",
                json!("wrong"),
            ),
        ] {
            let original = service
                .runtime()
                .storage
                .get_json(namespace, key)
                .unwrap()
                .unwrap();
            let mut changed = original.clone();
            changed[field] = replacement;
            service
                .runtime()
                .storage
                .put_json(namespace, key, changed, &context)
                .unwrap();
            assert_eq!(
                recovery_service
                    .handle_http("POST", "/orders/broker-recovery", recovery_body.clone())
                    .status,
                403,
                "{namespace}/{field}"
            );
            service
                .runtime()
                .storage
                .put_json(namespace, key, original, &context)
                .unwrap();
        }
        assert_eq!(sandbox.launches.load(Ordering::SeqCst), launches_before);
        // The controlled provider temporarily cannot find the original order.
        // Lookup may retry with a NEW recovery key, never by releasing submit.
        let sink_path = package.install_root.join(".f2-controlled-broker.sqlite");
        let held_path = package
            .install_root
            .join(".f2-controlled-broker-held.sqlite");
        std::fs::rename(&sink_path, &held_path).unwrap();
        let not_found_body = json!({"originalIdempotencyKey":"fixture-order","recoveryIdempotencyKey":"fixture-not-found"});
        assert_eq!(
            recovery_service
                .handle_http("POST", "/orders/broker-recovery", not_found_body.clone())
                .status,
            409
        );
        assert!(!sink_path.exists());
        let launches_after_missing = sandbox.launches.load(Ordering::SeqCst);
        assert_eq!(launches_after_missing, launches_before + 1);
        assert_eq!(
            recovery_service
                .handle_http("POST", "/orders/broker-recovery", not_found_body)
                .status,
            409
        );
        assert_eq!(
            sandbox.launches.load(Ordering::SeqCst),
            launches_after_missing
        );
        assert!(service
            .runtime()
            .storage
            .get_json("plugin_operation_receipts", "fixture-order")
            .unwrap()
            .is_none());
        std::fs::rename(&held_path, &sink_path).unwrap();
        let receipt: PluginOperationResponse = if scenario == Scenario::RestartRecovery {
            drop(warden);
            let handoff = TradeAssemblyService::test_local_handoff(db.to_string_lossy()).unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "broker_submission::e2e::restart_recovery_child",
                    "--nocapture",
                ])
                .env("F2_RECOVERY_CHILD_DB", &db)
                .env("F2_RECOVERY_CHILD_HANDOFF", handoff)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "child failed: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "child probe did not execute"
            );
            serde_json::from_value(
                service
                    .runtime()
                    .storage
                    .get_json("plugin_operation_receipts", "fixture-order")
                    .unwrap()
                    .unwrap(),
            )
            .unwrap()
        } else {
            let recovered = recovery_service.handle_http("POST", "/orders/broker-recovery", json!({"originalIdempotencyKey":"fixture-order","recoveryIdempotencyKey":"fixture-recovery"}));
            assert_eq!(recovered.status, 200, "{recovered:#?}");
            serde_json::from_value(recovered.body["receipt"].clone()).unwrap()
        };
        assert_eq!(receipt.payload["status"], "accepted");
        assert_eq!(receipt.payload["submissionCount"], 1);
        let expected_parent_launches = launches_before
            + if scenario == Scenario::RestartRecovery {
                1
            } else {
                2
            };
        assert_eq!(
            sandbox.launches.load(Ordering::SeqCst),
            expected_parent_launches
        );
        let mut replay = adapter.order_request.clone();
        replay.evidence_refs = adapter
            .quote
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .evidence_refs
            .clone();
        let replay_context = SideEffectContext::new(
            AuthorityContext::local_cli(),
            IdempotencyKey::new("fixture-order").unwrap(),
        );
        assert_eq!(
            operations.invoke(&replay, &replay_context).unwrap(),
            receipt
        );
        assert_eq!(
            sandbox.launches.load(Ordering::SeqCst),
            expected_parent_launches
        );
        *adapter.order.lock().unwrap() = Some(receipt);
        assert_eq!(
            service
                .runtime()
                .storage
                .list_json("plugin_broker_recovery_outcomes")
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            service
                .runtime()
                .storage
                .list_json("plugin_broker_dispatch_claims")
                .unwrap()
                .len(),
            1
        );
    }
    assert_eq!(
        adapter.quote.lock().unwrap().as_ref().unwrap().payload["quote"]["symbol"],
        "BTC/USD"
    );
    if !matches!(
        scenario,
        Scenario::Accepted
            | Scenario::GenericAccepted
            | Scenario::ReceiptStorageFailure
            | Scenario::LostResponse
            | Scenario::RestartRecovery
            | Scenario::AgentRecovery
    ) {
        assert!(adapter.order.lock().unwrap().is_none());
        assert!(
            !package
                .install_root
                .join(".f2-controlled-broker.sqlite")
                .exists(),
            "denied order reached sink: {scenario:?}"
        );
        assert_eq!(
            service
                .runtime()
                .storage
                .list_json("plugin_broker_submission_denials")
                .unwrap()
                .len(),
            1
        );
        let decisions = service
            .runtime()
            .storage
            .list_json(crate::finance_authority::DECISION_NS)
            .unwrap();
        let c5: Vec<_> = decisions
            .iter()
            .filter(|(_, value)| {
                value["request"]["pep_id"] == "pep-tradeassembly-broker-submission"
            })
            .collect();
        if scenario == Scenario::WardenDenied {
            assert_eq!(c5.len(), 1);
            assert_eq!(c5[0].1["decision"]["decision"], "deny");
        } else {
            assert!(c5.is_empty());
        }
        return;
    }
    let order = adapter.order.lock().unwrap().clone().unwrap();
    assert_eq!(order.payload["submissionCount"], 1);
    let sink = rusqlite::Connection::open_with_flags(
        package.install_root.join(".f2-controlled-broker.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (count, submissions): (i64, i64) = sink
        .query_row("SELECT COUNT(*), SUM(submissions) FROM orders", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!((count, submissions), (1, 1));
    let intents = service
        .runtime()
        .storage
        .list_json("broker_order_intents")
        .unwrap();
    assert_eq!(intents.len(), 1);
    let provenance = &intents[0].1["executionProvenance"];
    assert_eq!(provenance["kind"], "agent");
    assert_eq!(provenance["deploymentId"], "fixture-agent");
    assert!(provenance["runId"]
        .as_str()
        .is_some_and(|value| !value.is_empty()));
    assert!(provenance["bindingDigest"]
        .as_str()
        .is_some_and(|value| !value.is_empty()));
    assert!(service
        .runtime()
        .storage
        .list_json("execution_attempts")
        .unwrap()
        .is_empty());
    let decisions = service
        .runtime()
        .storage
        .list_json(crate::finance_authority::DECISION_NS)
        .unwrap();
    let c5: Vec<_> = decisions
        .iter()
        .filter(|(_, value)| value["request"]["pep_id"] == "pep-tradeassembly-broker-submission")
        .collect();
    assert_eq!(c5.len(), 1);
    let (command_id, decision) = c5[0];
    assert_eq!(decision["decision"]["decision"], "allow");
    assert_eq!(decision["request"]["idempotency_key"], "fixture-order");
    for namespace in [
        crate::finance_authority::RECEIPT_NS,
        crate::finance_authority::OUTCOME_NS,
    ] {
        assert_eq!(
            service
                .runtime()
                .storage
                .get_json(namespace, command_id)
                .unwrap()
                .is_some(),
            !(matches!(
                scenario,
                Scenario::LostResponse | Scenario::RestartRecovery | Scenario::AgentRecovery
            ) && namespace == crate::finance_authority::OUTCOME_NS),
            "missing {namespace}"
        );
    }
}

/// Disposable native fixture process; never used by a production adapter.
#[cfg(unix)]
struct OriginalCycleFixtureSandbox;
#[cfg(unix)]
impl crate::ports::VersionedPort for OriginalCycleFixtureSandbox {
    fn descriptors(&self) -> Vec<crate::ports::PortDescriptor> {
        vec![]
    }
}
#[cfg(unix)]
impl PluginProcessSandboxPort for OriginalCycleFixtureSandbox {
    fn spawn(&self, request: &PluginSandboxRequest) -> Result<SandboxedPluginProcess, String> {
        let child = Command::new(&request.executable)
            .current_dir(&request.install_root)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "controlled fixture unavailable")?;
        Ok(SandboxedPluginProcess::new(child, None))
    }
}

// Deterministic opt-in owner proof (no provider, Node or SRT dependency):
// F2_TEST_WARDEN_BINARY=/absolute/warden F2_TEST_CONTROLLED_BROKER_BINARY=/absolute/f2_controlled_broker
// cargo test --locked -p tradeassembly-runtime --lib scheduler_original_cycle_real_adapter_restore --offline -- --ignored
#[cfg(unix)]
#[test]
#[ignore = "requires explicit real Warden and controlled broker fixture binaries"]
fn scheduler_original_cycle_real_adapter_restore_never_resubmits() {
    use sha2::Digest;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    for accepted in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let db = root.join("runtime.db");
        let base =
            TradeAssemblyService::test_local_with_explicit_execution_driver(db.to_str().unwrap());
        let owner = LocalOwnerIdentity::for_database(&db).unwrap();
        let service = base.for_authenticated_invocation(&owner.issuer, &owner.subject, None, None);
        let mut warden = controlled_warden::ControlledWarden::start(&root);
        warden.allow_controlled_submission_for_mode("paper");
        let package = controlled_broker_package::install_controlled_package_for_mode(
            &service,
            &root,
            &PathBuf::from(
                std::env::var_os("F2_TEST_CONTROLLED_BROKER_BINARY").expect("controlled broker"),
            ),
            "paper",
        );
        if accepted {
            std::fs::write(
                package
                    .install_root
                    .join(".f2-controlled-broker-lose-response"),
                b"fixture",
            )
            .unwrap();
        }
        let checkpoint_dir = root.join("checkpoint-handshake");
        std::fs::create_dir(&checkpoint_dir).unwrap();
        std::fs::set_permissions(&checkpoint_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let deps = super::BrokerSubmissionDependencies {
            storage: service.runtime().storage.clone(),
            plugins: service.runtime().plugins.clone(),
            plugin_packages: service.runtime().plugin_packages.clone(),
            credentials: service.runtime().credentials.clone(),
            capability_resolver: service.runtime().capability_resolver.clone(),
            clock: service.runtime().clock.clone(),
            leases: service.runtime().leases.clone(),
            owner: owner.clone().into(),
        };
        let make_operations = || {
            crate::adapters::plugin_operations::LocalPluginOperations::with_external_host(
                deps.storage.clone(),
                deps.plugins.clone(),
                deps.credentials.clone(),
                deps.plugin_packages.clone(),
                deps.clock.clone(),
                Arc::new(OriginalCycleFixtureSandbox),
            )
            .with_broker_boundary(Arc::new(super::LocalBrokerSubmissionBoundary::new(
                deps.clone(),
                Arc::new(warden.authority.clone()),
            )))
        };
        let operations = make_operations().with_checkpoint_directory(checkpoint_dir.clone());
        let mut runtime = service.runtime().as_ref().clone();
        runtime.plugin_operations = Arc::new(operations);
        let service = service.with_test_runtime(runtime);
        let saved=service.handle_http("POST","/product/strategy-execution-configs/save",json!({
            "strategyId":"strat_local_btc_demo","mode":"paper","providerRef":"mandate-paper","accountRef":"account://mandate-paper/controlled",
            "dataProviderRef":"mandate-paper","dataAccountRef":"account://mandate-paper/controlled",
            "riskLimits":{"max_notional":25.0,"max_order_quantity":0.001},
            "capabilityBindings":{"req_bars":{"pluginInstanceRef":"sim","pluginRef":"tradeassembly.simbroker","operationId":"marketdata.bars.read_v1"}}}));
        assert_eq!(saved.status, 200, "{saved:?}");
        let activated=service.handle_http("POST","/product/strategy-execution-activations/activate",json!({"configId":saved.body["body"]["configId"],
            "idempotencyKey":"original-cycle-activation","acknowledgementIds":["user_logic","user_risk","no_advice"]}));
        assert_eq!(activated.status, 200, "{activated:?}");
        let activation_id = activated.body["body"]["activationId"]
            .as_str()
            .unwrap()
            .to_string();
        let watcher_dir = checkpoint_dir.clone();
        let watcher = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            let request_path = loop {
                let request = std::fs::read_dir(&watcher_dir)
                    .unwrap()
                    .filter_map(Result::ok)
                    .map(|entry| entry.path().join("request.json"))
                    .find(|path| path.is_file());
                if let Some(path) = request {
                    break path;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "admission checkpoint missing"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            let bytes = std::fs::read(&request_path).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            let ack = json!({"schemaVersion":"tradeassembly.execution_checkpoint_ack.v1","checkpointId":request["checkpointId"],
                "snapshotSha256":request["snapshotSha256"],"requestDigest":format!("{:x}",sha2::Sha256::digest(&bytes)),"status":if accepted {"durable"} else {"failed"}});
            let path = request_path.parent().unwrap().join("ack.pending");
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            file.write_all(&serde_json::to_vec(&ack).unwrap()).unwrap();
            file.sync_all().unwrap();
            std::fs::rename(path, request_path.parent().unwrap().join("ack.json")).unwrap();
            request_path.parent().unwrap().join("runtime.sqlite")
        });
        let result=service.handle_http_from_source("scheduler","POST","/scheduler/run",json!({"activationId":activation_id,"workerId":"original-cycle","maxCycles":1,"leaseTtlSeconds":60}));
        assert_eq!(result.status, 200, "{result:?}");
        assert!(
            result.body["body"]["ticks"]
                .as_array()
                .is_some_and(|values| !values.is_empty()),
            "{result:?}"
        );
        let snapshot = watcher.join().unwrap_or_else(|_| {
            panic!(
                "missing checkpoint: tick={} denials={:?}",
                result.body["body"]["ticks"],
                service
                    .runtime()
                    .storage
                    .list_json("plugin_broker_submission_denials")
                    .unwrap()
            )
        });
        let original_records = service
            .runtime()
            .storage
            .list_json("execution_pending_original_cycles")
            .unwrap();
        assert_eq!(original_records.len(), 1, "{result:?}");
        let original_key = original_records[0].0.clone();
        let sink = package.install_root.join(".f2-controlled-broker.sqlite");
        if accepted {
            assert!(sink.exists(), "order was not accepted");
            let conn = rusqlite::Connection::open(&sink).unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM orders", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, 1, "original order never reached accepted state");
        } else {
            assert!(
                !sink.exists(),
                "dispatch happened without durability acknowledgement"
            );
        }
        // Reopen the exact owned fixture from its admitted pre-dispatch snapshot.
        std::fs::copy(&snapshot, &db).unwrap();
        let base =
            TradeAssemblyService::test_local_with_explicit_execution_driver(db.to_str().unwrap());
        let mut runtime = base.runtime().as_ref().clone();
        runtime.plugin_operations = Arc::new(
            crate::adapters::plugin_operations::LocalPluginOperations::with_external_host(
                runtime.storage.clone(),
                runtime.plugins.clone(),
                runtime.credentials.clone(),
                runtime.plugin_packages.clone(),
                runtime.clock.clone(),
                Arc::new(OriginalCycleFixtureSandbox),
            ),
        );
        let restored = base
            .with_test_runtime(runtime)
            .for_authenticated_invocation(&owner.issuer, &owner.subject, None, None);
        let body = json!({"originalIdempotencyKey":original_key,"recoveryIdempotencyKey":"original-cycle-recovery"});
        let wrong = restored.for_authenticated_invocation(&owner.issuer, "wrong-owner", None, None);
        assert_eq!(
            wrong
                .handle_http("POST", "/execution/recover-original", body.clone())
                .status,
            403
        );
        if accepted {
            for (field, replacement) in [
                ("accountRef", json!("wrong-account")),
                ("activePackageSha256", json!("wrong-package")),
                ("credentialRevision", json!(99)),
            ] {
                let current = restored
                    .runtime()
                    .plugins
                    .get_instance("mandate-paper")
                    .unwrap()
                    .unwrap();
                let mut changed = current.clone();
                changed[field] = replacement;
                let context = SideEffectContext::new(
                    AuthorityContext::local_cli(),
                    IdempotencyKey::new(format!("corrupt-{field}")).unwrap(),
                );
                restored
                    .runtime()
                    .plugins
                    .put_instance("mandate-paper", changed, &context)
                    .unwrap();
                assert_eq!(
                    restored
                        .handle_http("POST", "/execution/recover-original", body.clone())
                        .status,
                    403,
                    "{field}"
                );
                restored
                    .runtime()
                    .plugins
                    .put_instance("mandate-paper", current, &context)
                    .unwrap();
            }
            // A transaction interruption after lookup must leave the whole cycle pending.
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TRIGGER cycle_fault BEFORE INSERT ON tradeassembly_kv WHEN NEW.namespace='execution_original_cycle_recoveries' BEGIN SELECT RAISE(ABORT,'controlled interruption'); END;").unwrap();
            assert_eq!(
                restored
                    .handle_http("POST", "/execution/recover-original", body.clone())
                    .status,
                409
            );
            assert_eq!(
                restored
                    .runtime()
                    .storage
                    .get_json("execution_runs", &format!("run_{activation_id}"))
                    .unwrap()
                    .unwrap()["cycle"],
                0
            );
            conn.execute_batch("DROP TRIGGER cycle_fault;").unwrap();
            let recovered =
                restored.handle_http("POST", "/execution/recover-original", body.clone());
            assert_eq!(recovered.status, 200, "{recovered:?}");
            assert_eq!(recovered.body["state"], "recovered");
            assert_eq!(recovered.body["activationState"], "stopped");
            assert_eq!(recovered.body["schedulerConfirmed"], false);
            assert_eq!(
                recovered.body,
                restored
                    .handle_http("POST", "/execution/recover-original", body.clone())
                    .body
            );
            assert_eq!(
                restored
                    .runtime()
                    .storage
                    .list_json("execution_ticks")
                    .unwrap()
                    .len(),
                1
            );
            let conn = rusqlite::Connection::open(&sink).unwrap();
            let counts: (i64, i64) = conn
                .query_row("SELECT COUNT(*),SUM(submissions) FROM orders", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .unwrap();
            assert_eq!(counts, (1, 1));
        } else {
            assert_eq!(
                restored
                    .handle_http("POST", "/execution/recover-original", body)
                    .status,
                409
            );
            assert!(!sink.exists(), "recovery dispatched an absent order");
        }
        warden.stop();
    }
}
