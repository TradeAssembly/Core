// Explicit test-only Studio wire fixture. Never linked into a customer binary.
use crate::service::TradeAssemblyService;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, sync::Arc, time::Duration};

pub(super) struct PaperInputs {
    facts: crate::ports::InstalledPluginPackage,
    sizing: crate::ports::InstalledPluginPackage,
    broker: crate::ports::InstalledPluginPackage,
    research: bool,
}

impl PaperInputs {
    pub(super) fn install(s: &TradeAssemblyService, root: &std::path::Path) -> Self {
        Self {
            facts: super::install_execution_package(s, root, false),
            sizing: super::install_execution_package(s, root, true),
            broker: super::install_v2_broker_fixture(s, root, "reject"),
            research: false,
        }
    }

    pub(super) fn install_research(s: &TradeAssemblyService, root: &std::path::Path) -> Self {
        Self {
            facts: super::install_execution_package_with_health(s, root, false, true),
            sizing: super::install_execution_package_with_modes(s, root, true, false, true),
            broker: super::install_v2_broker_fixture(s, root, "settlement_reject"),
            research: true,
        }
    }

    pub(super) fn bind(&self, s: &TradeAssemblyService, spec: &mut Value, bindings: &mut Value) {
        use tradeassembly_plugin_sdk::execution_snapshot as obs;
        spec["stages"]["sizing"]["substeps"][0]["config"] = json!({"tradeassembly.order_plan":{
            "schemaVersion":"tradeassembly.order_plan_policy.v1","calculationNode":"exec_calc",
            "semanticsVersion":"fixture.execution.v1","sourceNodes":{"account_data":"exec_account","instrument_metadata":"exec_metadata","pricing_quote":"exec_quote"},
            "parameters":{"quantity":"0.4"},"positionAction":"buy_to_open","timeInForce":"day",
            "feeCashCap":"1","maxPurchaseCash":"50","maxPremiumGross":"100","maxQuantity":"1",
            "maximumAskMultiple":"1","maxSignalAgeMs":600000,"maxSnapshotAgeMs":30000,"quoteProfiles":["fixture-quote.v1"]
        }});
        if self.research {
            spec["stages"]["order_strategy"]["policy"]["allowed_order_types"] = json!(["limit"]);
            spec["stages"]["exit_policy"]["config"] = json!({"tradeassembly.managed_exit.v1":{
                "entryBasis":"provider_final_gross_excluding_fees",
                "rules":{"schemaVersion":"tradeassembly.position_exit_rules.v1","priceBasis":"bid","stopLossRatio":null,"trailingRatio":null,"trailingStart":null,"reversalSignal":"typed.exit","precedence":["reversal"],"maxQuoteAgeMs":30000},
                "feeCashCap":"1","maxLimitSlippageRatio":"0.01","timeInForce":"day","maxReversalAgeMs":30000
            }});
            spec["stages"]["exit_policy"]["policy"]["triggers"] =
                json!([{"id":"reversal","kind":"indicator","scope":"full_position"}]);
            spec["stages"]["exit_policy"]["policy"]["composition"] = json!("priority");
            spec["stages"]["exit_policy"]["policy"]["precedence"] = json!(["reversal"]);
        }
        for (id, op, package, schemas, stage, capability) in [
            (
                "exec_account",
                "execution_account",
                &self.facts,
                vec![obs::ACCOUNT_SCHEMA],
                "sizing",
                "test.execution.execution_account@1",
            ),
            (
                "exec_metadata",
                "execution_metadata",
                &self.facts,
                vec![obs::METADATA_SCHEMA],
                "sizing",
                "test.execution.execution_metadata@1",
            ),
            (
                "exec_quote",
                "execution_quote",
                &self.facts,
                vec![obs::QUOTE_SCHEMA],
                "sizing",
                "test.execution.execution_quote@1",
            ),
            (
                "exec_calc",
                "plan_calculate",
                &self.sizing,
                vec![
                    tradeassembly_plugin_sdk::execution_calculation::INPUT_SCHEMA,
                    tradeassembly_plugin_sdk::execution_calculation::OUTPUT_SCHEMA,
                ],
                "sizing",
                "test.execution.plan_calculate@1",
            ),
            (
                "exec_broker",
                crate::broker_submission::v2::SUBMIT_OPERATION,
                &self.broker,
                vec![
                    tradeassembly_plugin_sdk::broker_v2::SUBMIT_SCHEMA,
                    tradeassembly_plugin_sdk::broker_v2::OBSERVATION_SCHEMA,
                ],
                "order_strategy",
                crate::broker_submission::v2::SUBMIT_CAPABILITY,
            ),
        ] {
            let mut requirement = spec["capability_requirements"]["required"][0].clone();
            requirement["requirement_id"] = json!(id);
            requirement["capability"] = json!(capability);
            requirement["required_for"] = if self.research && id == "exec_calc" {
                json!(["paper", "backtest"])
            } else {
                json!(["paper"])
            };
            requirement["stage_refs"] = json!([stage]);
            requirement["substep_refs"] = json!([]);
            requirement["dependency_refs"] = json!([]);
            requirement["constraints"] = json!({"schema_refs":schemas,"data_shapes":[],"fields":[],"input_paths":[],"operations":[],"deterministic":false,"replayable":false});
            spec["capability_requirements"]["required"]
                .as_array_mut()
                .unwrap()
                .push(requirement);
            bindings[id] = json!({"pluginInstanceRef":package.plugin_ref,"pluginRef":package.plugin_ref,"operationId":op});
            if id != "exec_calc" {
                bindings[id]["accountRef"] = json!(format!(
                    "account://{}/fixture.paper.provider",
                    package.plugin_ref
                ));
            }
            s.runtime().storage.put_json("entitlement_grants",capability,json!({"grantId":capability,"profile":"local_full","source":"test","capability":capability,"effect":"allow","state":"active","scope":"global","sourceType":"test","sourceRef":null,"precedence":10,"limits":{},"issuedAt":null,"expiresAt":null,"revokedAt":null,"reason":null}),&super::ctx("wire-paper-grant")).unwrap();
        }
    }
}

pub(super) struct Settings {
    stage: PathBuf,
    issuer: String,
    credential: String,
    port: u16,
    pub(super) resume: bool,
    warden: crate::finance_authority::tests::MockServer,
}
impl Settings {
    pub(super) fn from_env() -> Option<Self> {
        let stage = std::env::var_os("F2_STUDIO_TYPED_WIRE_STAGE")?;
        let stage = fs::canonicalize(stage).expect("existing disposable wire stage");
        let issuer = std::env::var("F2_STUDIO_TYPED_WIRE_ISSUER").expect("test issuer");
        let url = url::Url::parse(&issuer).expect("test issuer URL");
        assert_eq!(url.scheme(), "http");
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        let credential =
            std::env::var("F2_STUDIO_TYPED_WIRE_KEY").expect("test transport credential");
        assert!(credential.len() >= 32);
        let port = std::env::var("F2_STUDIO_TYPED_WIRE_CORE_PORT")
            .unwrap()
            .parse()
            .unwrap();
        assert_ne!(port, 0);
        Some(Self {
            stage,
            issuer,
            credential,
            port,
            resume: std::env::var("F2_STUDIO_TYPED_WIRE_RESUME").as_deref() == Ok("1"),
            warden: crate::finance_authority::tests::spawn_mock_warden(crate::finance_authority::tests::MockBehavior::Allow),
        })
    }
    pub(super) fn owner(&self) -> (String, String) {
        (
            self.issuer.clone(),
            crate::adapters::studio_identity::stable_actor(&self.issuer, "tradeassembly-e2e-user"),
        )
    }
    pub(super) fn configure(&self, service: &TradeAssemblyService) -> TradeAssemblyService {
        let mut runtime = (*service.runtime()).clone();
        runtime.identity = Arc::new(
            crate::adapters::local::system::LocalOidcIdentity::with_trusted_studio_credential(
                service.db(),
                &self.issuer,
                "tradeassembly-e2e",
                Some(self.credential.clone()),
            )
            .unwrap(),
        );
        TradeAssemblyService::from_runtime(service.db(), runtime)
    }
    pub(super) fn with_checkpoint_interrupt(&self, service: &TradeAssemblyService) -> TradeAssemblyService {
        let mut runtime = (*service.runtime()).clone();
        runtime.plugin_operations = Arc::new(CheckpointInterrupt {
            inner: runtime.plugin_operations.clone(),
            storage: runtime.storage.clone(),
            stage: self.stage.clone(),
        });
        TradeAssemblyService::from_runtime(service.db(), runtime)
    }
    pub(super) fn with_research_policy(&self, service: &TradeAssemblyService) -> TradeAssemblyService {
        use crate::adapters::local::research_capacity::{HostResearchCapacity, HostResearchCapacityConfig};
        let Ok(raw) = std::env::var("F2_STUDIO_TYPED_WIRE_RESEARCH_POLICY") else {
            return service.clone();
        };
        let config: HostResearchCapacityConfig = serde_json::from_str(&raw).expect("wire research policy");
        let mut runtime = (*service.runtime()).clone();
        runtime.research_capacity = Some(Arc::new(HostResearchCapacity::new(&config).unwrap()));
        service.clone().with_test_runtime(runtime)
    }
    pub(super) fn broker_boundary(&self, service: &TradeAssemblyService) -> Arc<dyn crate::ports::BrokerSubmissionPort> {
        let runtime = service.runtime();
        Arc::new(crate::broker_submission::AuthenticatedPaperBrokerSubmissionBoundary::new(
            crate::broker_submission::AuthenticatedPaperPorts {
                storage: runtime.storage.clone(), plugins: runtime.plugins.clone(), plugin_packages: runtime.plugin_packages.clone(),
                credentials: runtime.credentials.clone(), capability_resolver: runtime.capability_resolver.clone(),
                clock: runtime.clock.clone(), leases: runtime.leases.clone(), identity: runtime.identity.clone(),
            }, Arc::new(crate::finance_authority::WardenSidecarAuthority::new(
                &self.warden.base_url, "test-warden-token-with-at-least-32-bytes",
                crate::finance_authority::REQUIRED_WARDEN_SERVICE_VERSION,
            ).unwrap()),
        ))
    }
    pub(super) fn resume_server(&self) {
        let ready: Value =
            serde_json::from_slice(&fs::read(self.stage.join("core-ready.json")).unwrap()).unwrap();
        let root = fs::canonicalize(ready["fixtureRoot"].as_str().unwrap()).unwrap();
        let db = fs::canonicalize(ready["dbPath"].as_str().unwrap()).unwrap();
        assert_eq!(db.parent(), Some(root.as_path()));
        assert_eq!(db.file_name().unwrap(), "service.db");
        let mut runtime = crate::adapters::local::test_runtime(db.to_str().unwrap());
        runtime.plugin_packages = Arc::new(
            crate::adapters::plugin_packages::LocalPluginPackageStore::new(
                root.join("package-store"),
            )
            .unwrap(),
        );
        let base = self.configure(&TradeAssemblyService::from_runtime(db.to_str().unwrap(), runtime));
        let mut runtime = (*base.runtime()).clone();
        // Reopen the same installed synthetic packages through the same native
        // fixture host. This is deliberately not production sandbox evidence.
        runtime.plugin_operations = Arc::new(
            crate::adapters::plugin_operations::LocalPluginOperations::with_external_host(
                runtime.storage.clone(), runtime.plugins.clone(), runtime.credentials.clone(),
                runtime.plugin_packages.clone(), runtime.clock.clone(),
                Arc::new(super::TracedFixtureSandbox),
            ).with_broker_boundary(self.broker_boundary(&base)),
        );
        let service = self.configure(&TradeAssemblyService::from_runtime(
            db.to_str().unwrap(),
            runtime,
        ));
        self.serve(&service, ready);
    }
    pub(super) fn serve(&self, service: &TradeAssemblyService, ready: Value) {
        self.serve_with_agent(service, ready, None);
    }
    pub(super) fn serve_with_agent(
        &self,
        service: &TradeAssemblyService,
        mut ready: Value,
        mut agent: Option<Box<dyn FnMut(Value) -> Value + Send>>,
    ) {
        assert!(ready["runId"].as_str().is_some());
        assert!(ready["secondRunId"].as_str().is_some());
        let service = self.with_research_policy(&self.configure(service));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", self.port))
                .await
                .unwrap();
            ready["pid"] = json!(std::process::id());
            ready["origin"] = json!(format!("http://127.0.0.1:{}", self.port));
            let name = if self.resume {
                "core-restarted.json"
            } else {
                "core-ready.json"
            };
            let pending = self.stage.join(format!("{name}.pending"));
            fs::write(&pending, serde_json::to_vec(&ready).unwrap()).unwrap();
            fs::rename(pending, self.stage.join(name)).unwrap();
            let stop = self.stage.join("stop-core");
            let agent_request = self.stage.join("agent-command.json");
            let agent_stage = self.stage.clone();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(420);
            axum::serve(listener, crate::http::build_router(service))
                .with_graceful_shutdown(async move {
                    while !stop.exists() {
                        if agent.is_some() {
                            if agent_request.exists() {
                                let bytes = fs::read(&agent_request).unwrap();
                                assert!(bytes.len() <= 8192);
                                let request: Value = serde_json::from_slice(&bytes).unwrap();
                                let sequence = request["sequence"].as_u64().unwrap();
                                assert!((1..=3).contains(&sequence));
                                fs::remove_file(&agent_request).unwrap();
                                let mut invoke = agent.take().unwrap();
                                let (invoke, result) = tokio::task::spawn_blocking(move || {
                                    let result = invoke(request);
                                    (invoke, result)
                                })
                                .await
                                .unwrap();
                                agent = Some(invoke);
                                let pending = agent_stage.join("agent-result.pending");
                                fs::write(&pending, serde_json::to_vec(&result).unwrap()).unwrap();
                                fs::rename(
                                    pending,
                                    agent_stage.join(format!("agent-result-{sequence}.json")),
                                )
                                .unwrap();
                            }
                        }
                        assert!(
                            tokio::time::Instant::now() < deadline,
                            "Studio wire fixture deadline exceeded"
                        );
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                })
                .await
                .unwrap();
        });
    }
}

// Bounded fault injection, linked only into the disposable test executable.
// Never edits a job, checkpoint, lease, identity or execution authority.
struct CheckpointInterrupt {
    inner: Arc<dyn crate::ports::PluginOperationPort>,
    storage: Arc<dyn crate::ports::StoragePort>,
    stage: PathBuf,
}
impl crate::ports::VersionedPort for CheckpointInterrupt {
    fn descriptors(&self) -> Vec<crate::ports::PortDescriptor> { self.inner.descriptors() }
}
impl crate::ports::PluginOperationPort for CheckpointInterrupt {
    fn verify_broker_boundary(&self) -> Result<(), String> { self.inner.verify_broker_boundary() }
    fn recover_ambiguous_broker_order(&self, plan: &crate::broker_submission::BrokerOrderRecoveryPlan, context: &crate::ports::SideEffectContext) -> Result<crate::ports::PluginOperationResponse, String> {
        self.inner.recover_ambiguous_broker_order(plan, context)
    }
    fn reconcile_order_v2(&self, source: &crate::broker_submission::v2::OrderPlanSource, context: &crate::ports::SideEffectContext) -> Result<crate::broker_submission::v2::RecoveryResult, String> {
        self.inner.reconcile_order_v2(source, context)
    }
    fn invoke_order_v2(&self, request: &crate::ports::PluginOperationRequest, context: &crate::ports::SideEffectContext, source: &crate::broker_submission::v2::OrderPlanSource) -> Result<crate::ports::PluginOperationResponse, String> {
        self.inner.invoke_order_v2(request, context, source)
    }
    fn invoke(&self, request: &crate::ports::PluginOperationRequest, context: &crate::ports::SideEffectContext) -> Result<crate::ports::PluginOperationResponse, String> {
        if request.operation_id == "research_counter" {
            if let Ok(id) = fs::read_to_string(self.stage.join("interrupt-job")) {
                if let Some(job) = self.storage.get_json("session_dispatch_jobs_v1", id.trim())? {
                    let has_checkpoint = job["results"].as_object().is_some_and(|results| results.keys().any(|key| key.starts_with("evaluate:")));
                    if has_checkpoint && job["status"] != "complete" {
                        let pending = self.stage.join("core-interrupted.json.pending");
                        fs::write(&pending, serde_json::to_vec(&json!({"pid":std::process::id(),"job":job})).unwrap()).map_err(|_| "fixture_interrupt_write_failed")?;
                        fs::rename(pending, self.stage.join("core-interrupted.json")).map_err(|_| "fixture_interrupt_write_failed")?;
                        // The runner must kill this process. Timeout is a failure,
                        // never permission to continue the interrupted operation.
                        std::thread::sleep(Duration::from_secs(60));
                        return Err("fixture_interrupt_deadline_exceeded".into());
                    }
                }
            }
        }
        self.inner.invoke(request, context)
    }
}
