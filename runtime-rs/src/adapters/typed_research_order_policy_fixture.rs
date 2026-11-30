// Native publisher qualification of historical policy calculations; no broker effects.
#[test]
#[ignore = "requires native fixture plugin build"]
fn native_typed_order_policy_retains_calculations_across_restart_and_recompute() {
    exercise_native_typed_order_policy(None, false);
}
#[test]
#[ignore = "requires native fixture plugin build"]
fn native_typed_held_out_uses_later_verified_data_with_fixed_strategy() {
    exercise_native_typed_order_policy(None, true);
}
fn exercise_native_typed_order_policy(
    wire: Option<&typed_research_wire::Settings>,
    qualify_holdout: bool,
) {
    crate::build_identity::install("1111111111111111111111111111111111111111").unwrap();
    let asset = TypedResearchAsset::Equity;
    let operations = Arc::new(ForwardNative::default());
    let (dir, base, _, _) = data_plans::tests::fixture_service(Some(operations.clone()));
    let (base, issuer, subject) = if let Some(settings) = wire {
        let (issuer, subject) = settings.owner();
        (
            settings.with_checkpoint_interrupt(&settings.configure(&base)),
            issuer,
            subject,
        )
    } else {
        // The native fixture uses actual local-process identity, just like the
        // owning dispatch fixtures. A synthetic invocation label cannot resolve
        // through the runtime identity port and must not admit scheduled work.
        let db = std::path::Path::new(base.db()).canonicalize().unwrap();
        let owner = crate::local_owner_identity::LocalOwnerIdentity::for_database(&db).unwrap();
        let mut runtime = (*base.runtime()).clone();
        runtime.identity = Arc::new(
            crate::adapters::local::system::LocalOwnerIdentityPort::new(db.to_str().unwrap())
                .unwrap(),
        );
        (
            crate::service::TradeAssemblyService::from_runtime(base.db(), runtime),
            owner.issuer,
            owner.stable_identity_id,
        )
    };
    let service = base.for_authenticated_invocation(&issuer, &subject, None, None);
    let package = install_typed_research_package(&service, dir.path(), asset);
    let paper = typed_research_wire::PaperInputs::install_research(&service, dir.path());
    for instance in service.runtime().plugins.list_instances().unwrap() {
        service
            .bind_owned_object("plugin_instance", instance["instanceRef"].as_str().unwrap())
            .unwrap();
    }
    let mut native = crate::adapters::plugin_operations::LocalPluginOperations::with_external_host(
        service.runtime().storage.clone(),
        service.runtime().plugins.clone(),
        service.runtime().credentials.clone(),
        service.runtime().plugin_packages.clone(),
        service.runtime().clock.clone(),
        Arc::new(TracedFixtureSandbox),
    );
    if let Some(settings) = wire {
        native = native.with_broker_boundary(settings.broker_boundary(&service));
    }
    *operations.0.lock().unwrap() = Some(native);
    // Establish the genuine credential-generation and account-health receipt
    // through the existing read boundary before opting into automatic refresh.
    refresh_managed_math_account_health(&service, dir.path(), "bootstrap");
    let (scope, bindings) = typed_research_scope(&service, &package, asset, Some(&paper));
    let end =
        service.runtime().clock.trusted_now_ms().unwrap() - if qualify_holdout || wire.is_some() { 6000 } else { 0 };
    let start = end - 6000;
    let (plan, capture) =
        typed_research_capture_plan(&service, &scope, &bindings, "backtest", start, end, asset);
    let snapshot = typed_research_fill_series(&service, &scope, &plan, start, end, asset);
    let mut config =
        typed_research_configuration(&service, &scope, &plan, &capture, &snapshot, asset);
    let version = service
        .runtime()
        .storage
        .list_json("strategy_versions")
        .unwrap()
        .into_iter()
        .map(|(_, v)| v)
        .find(|v| v["id"] == scope.strategy_version_id)
        .unwrap();
    let entry: crate::service::order_plans::Policy = serde_json::from_value(
        version["spec"]["stages"]["sizing"]["substeps"][0]["config"]["tradeassembly.order_plan"]
            .clone(),
    )
    .unwrap();
    let exit: crate::service::order_plans::management::ExitPolicy = serde_json::from_value(
        version["spec"]["stages"]["exit_policy"]["config"]["tradeassembly.managed_exit.v1"].clone(),
    )
    .unwrap();
    let graph = service
        .runtime()
        .storage
        .get_json(
            "capability_graph_revisions",
            &config.capability_graph.revision_id,
        )
        .unwrap()
        .unwrap();
    let selected: crate::ports::CapabilitySelection = serde_json::from_value(
        graph["graph"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["nodeId"] == "exec_calc")
            .unwrap()["selected"]
            .clone(),
    )
    .unwrap();
    let pin = crate::service::data_binding::pin(&service, &selected).unwrap();
    use crate::backtest_contracts::*;
    let c = &mut config;
    c.execution.order_type = BacktestOrderType::Limit;
    let b = c.typed_evaluation.as_mut().unwrap();
    let available = |value: Value| json!({"status":"available","value":value});
    b.schema_version = "tradeassembly.typed-backtest-binding.v3".into();
    b.quantity_micros = 0;
    b.warmup_observations = Some(0);
    b.calendar_evidence = Some(TypedCalendarEvidence {
        kind: TypedCalendarEvidenceKind::ProviderBarSessions,
        calendar: c.dataset.calendar.clone(),
        timezone: c.dataset.timezone.clone(),
        purpose: TypedCalendarPurpose::ResearchSimulationOnly,
        acknowledge_research_assumption: false,
        acknowledge_each_bar_instead_of_session_triggers: true,
    });
    b.order_policy_model = Some(serde_json::from_value(json!({
        "schemaVersion":"tradeassembly.research-order-policy-model.v1",
        "policySha256":crate::data_pipeline::canonical_sha256(&entry).unwrap(),"calculationSha256":crate::data_pipeline::canonical_sha256(&pin).unwrap(),"exitPolicySha256":crate::data_pipeline::canonical_sha256(&exit).unwrap(),
        "metadata":{
            "schemaVersion":"tradeassembly.execution_instrument_metadata.v1",
            "instrumentId":"SPY","providerSymbol":"SPY","assetClass":"equity","instrumentFamily":"equity",
            "time":{"observedAtMs":b.event_start_ms,"knownAtMs":b.as_of_ms,"basis":"host_acquired"},
            "quantityUnit":available(json!("shares")),"multiplier":available(json!("1")),
            "quoteCurrency":available(json!({"code":"USD","decimals":2})),
            "minimumQuantity":available(json!("0.001")),"quantityIncrement":available(json!("0.001")),
            "priceIncrement":available(json!("0.01")),"tradable":available(json!(true)),
            "expiresAtMs":available(Value::Null),"standardDeliverable":available(json!(true))
        },
        "accountModel":"isolated_long_only_cash","quoteModel":"completed_bar_close_with_declared_half_spread",
        "halfSpreadMicros":10000,"fillModel":"full_limit_next_observation_within_day_session",
        "acknowledgeResearchAssumptions":true
    })).unwrap());

    assert!(config.validate().ready, "{:?}", config.validate());
    let mut unacknowledged = config.clone();
    unacknowledged
        .typed_evaluation
        .as_mut()
        .unwrap()
        .calendar_evidence
        .as_mut()
        .unwrap()
        .acknowledge_each_bar_instead_of_session_triggers = false;
    let denied = service.handle_http(
        "POST",
        "/backtests",
        json!({"configuration":unacknowledged,"idempotencyKey":"policy-native-unmodeled-schedule"}),
    );
    assert_eq!(denied.status, 400, "{}", denied.body);
    assert_eq!(
        denied.body["error"]["code"],
        "typed_backtest_required_stage_unsupported"
    );
    let created = service.handle_http(
        "POST",
        "/backtests",
        json!({"configuration":config,"idempotencyKey":"policy-native-create"}),
    );
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.body["runId"].as_str().unwrap();
    let receipts = |s: &crate::service::TradeAssemblyService| {
        s.runtime()
            .storage
            .list_json("typed_backtest_order_calculations_v1")
            .unwrap()
    };
    let mut restored = service.clone();
    let mut completed = false;
    for step in 0..16 {
        let before = receipts(&restored).len();
        let response = restored.handle_http("POST","/backtests:process",json!({"runId":id,"worker":"policy-native","idempotencyKey":format!("policy-step-{step}")}));
        assert!(matches!(response.status, 200 | 202), "{}", response.body);
        let after = receipts(&restored).len();
        assert!(after <= before + 1, "one bounded calculation per turn");
        restored = crate::service::TradeAssemblyService::from_runtime(
            service.db(),
            (*service.runtime()).clone(),
        )
        .for_authenticated_invocation(&issuer, &subject, None, None);
        if response.body["status"] == "completed" {
            completed = true;
            break;
        }
    }
    assert!(
        completed,
        "policy research must complete after service recreation"
    );
    let result = restored
        .runtime()
        .backtests
        .get_result(id)
        .unwrap()
        .unwrap();
    result.verify().unwrap();
    let evidence = result
        .content
        .typed_evaluation
        .as_ref()
        .unwrap()
        .order_policy
        .as_ref()
        .unwrap();
    assert!(!evidence.calculations.is_empty());
    assert_eq!(receipts(&restored).len(), evidence.calculations.len());
    assert!(evidence
        .calculations
        .iter()
        .any(|c| c["kind"] == "pinned_pure_calculator"));
    assert!(evidence
        .calculations
        .iter()
        .any(|c| c["kind"] == "published_managed_close"));
    assert!(!result.content.fills.is_empty());
    let manifest = restored
        .runtime()
        .backtests
        .get_manifest(id)
        .unwrap()
        .unwrap();
    let started = restored.handle_http("POST",&format!("/backtests/{id}/recomputations"),json!({"request":{
        "schemaVersion":"tradeassembly.typed_backtest_recompute_command.v1","kind":"start","scope":scope,"runId":id,
        "expectedManifestHash":manifest.manifest_hash,"expectedResultHash":result.result_hash,"idempotencyKey":"policy-recompute"}}));
    assert_eq!(started.status, 202, "{}", started.body);
    let rid = started.body["recomputationId"].as_str().unwrap();
    let path = format!("/backtests/{id}/recomputations/{rid}");
    let mut state = started.body.clone();
    for step in 0..16 {
        let request = json!({"request":{"schemaVersion":"tradeassembly.typed_backtest_recompute_command.v1","kind":"advance","scope":scope,"runId":id,"recomputationId":rid,"expectedStateSha256":state["stateSha256"],"idempotencyKey":format!("policy-recompute-{step}")}});
        let response = restored.handle_http("POST", &format!("{path}/advance"), request.clone());
        assert!(matches!(response.status, 200 | 202), "{}", response.body);
        let retained = receipts(&restored);
        let retry = restored.handle_http("POST", &format!("{path}/advance"), request);
        assert_eq!(retry.body["duplicate"], true);
        assert!(retry.body["commandId"]
            .as_str()
            .is_some_and(|id| !id.is_empty()));
        let mut replayed = retry.body.clone();
        replayed.as_object_mut().unwrap().remove("duplicate");
        replayed.as_object_mut().unwrap().remove("commandId");
        assert_eq!(
            replayed, response.body,
            "lost response retains the exact product outcome"
        );
        assert_eq!(
            receipts(&restored),
            retained,
            "retry cannot calculate next occurrence"
        );
        state = response.body;
        restored = crate::service::TradeAssemblyService::from_runtime(
            service.db(),
            (*service.runtime()).clone(),
        )
        .for_authenticated_invocation(&issuer, &subject, None, None);
        if state["phase"] == "completed" {
            break;
        }
    }
    assert_eq!(state["phase"], "completed", "{state}");
    assert_eq!(
        restored
            .runtime()
            .backtests
            .get_result(id)
            .unwrap()
            .unwrap(),
        result,
        "recompute preserves original"
    );
    let report = restored.handle_http("GET", &format!("/backtests/{id}/report"), json!({}));
    assert_eq!(report.status, 200, "{}", report.body);
    if qualify_holdout {
        qualify_native_held_out(&restored, &scope, &bindings, id, end, end + 6000, asset);
    }
    let consumers =
        typed_research_consumers(&restored, &scope, &snapshot, id, &report.body["report"]);
    let (prepared, schedule, dispatch) = prepare_native_research_paper(
        &restored, &scope, &bindings, start, end, asset, "native-original-paper",
    );
    let mut scheduled_evaluation = Value::Null;
    if wire.is_none() {
        let request = serde_json::from_value(dispatch.clone()).unwrap();
        let job = crate::service::session_dispatch::enqueue(&restored, request).unwrap();
        let mut current = job;
        for _ in 0..16 {
            current =
                crate::service::session_dispatch::advance(&restored, &current.job_id).unwrap();
            if matches!(
                current.status,
                crate::service::session_dispatch::Status::Complete
            ) {
                break;
            }
        }
        assert_eq!(
            current.status,
            crate::service::session_dispatch::Status::Complete,
            "{current:?}"
        );
        scheduled_evaluation = serde_json::to_value(current).unwrap();
    }
    write_screen_interface_evidence(
        "typed_policy_research",
        "canonical-native-policy.json",
        &json!({
            "configuration":config,"result":result,"report":report.body,"recomputation":state,
            "consumers":consumers,"paperPreparation":prepared,"paperSchedule":schedule,"dispatchTemplate":dispatch,"scheduledEvaluation":scheduled_evaluation,
            "qualification":"native synthetic publisher, modeled historical ledger, published managed reversal policy; service recreation and exact result recomputation; no actual broker calls or installed-product qualification"
        }),
    );
    if let Some(settings) = wire {
        let root = dir.keep();
        // Seeded diagnostics are not customer starts. From this boundary onward,
        // MCP and Studio HTTP use the same optional host admission policy.
        let restored = settings.with_research_policy(&restored);
        let agent_service = restored.clone();
        let agent_scope = scope.clone();
        let mut next_sequence = 1;
        let agent = move |request: Value| {
            let sequence = request["sequence"].as_u64().unwrap();
            assert_eq!(sequence, next_sequence);
            next_sequence += 1;
            match sequence {
                1 => propose_native_variant(&agent_service, &agent_scope.strategy_id, 2.0),
                2 => {
                    reviewed_native_version(
                        &agent_service,
                        &agent_scope.strategy_id,
                        request["publishedVersionId"].as_str().unwrap(),
                        2.0,
                    );
                    propose_native_variant(&agent_service, &agent_scope.strategy_id, 4.0)
                }
                3 => prepare_native_variant_batch(
                    &agent_service,
                    &agent_scope,
                    &bindings,
                    &config,
                    asset,
                    &request["versionIds"],
                ),
                _ => panic!("unexpected agent fixture command"),
            }
        };
        settings.serve_with_agent(&restored, json!({"dbPath":restored.db(),"fixtureRoot":root,
            "strategyId":scope.strategy_id,"runId":id,"secondRunId":consumers["secondBacktest"]["runId"],
            "paperConfigId":prepared["body"]["configId"],"dispatchTemplate":dispatch}), Some(Box::new(agent)));
    }
}

fn prepare_native_research_paper(
    restored: &crate::service::TradeAssemblyService,
    scope: &data_plans::PlanScope,
    bindings: &Value,
    start: i64,
    end: i64,
    asset: TypedResearchAsset,
    key: &str,
) -> (Value, Value, Value) {
    let (paper_plan, paper_capture) =
        typed_research_capture_plan(restored, scope, bindings, "paper", start, end, asset);
    let mut prepared_request = json!({
        "strategyId":scope.strategy_id,"versionId":scope.strategy_version_id,
        "mode":"paper","accountMode":"paper","idempotencyKey":format!("{key}:prepare"),
        "typedExecution":{"scope":scope,"capabilityGraphRevision":paper_plan.content.plan.request.capability_graph_revision,"brokerRequirementRef":"exec_broker",
            "automaticExecution":{"sourceInputs":{"account_data":{},"instrument_metadata":{},"pricing_quote":{}},"maxSubjectsPerOccurrence":1,
                "management":{"cadenceMs":1000,"maxPositionsPerRound":1,
                    "sourceInputs":{"account_data":{},"instrument_metadata":{},"pricing_quote":{}},
                    "reversalEvaluation":{"schemaVersion":"tradeassembly.management_reversal_evaluation.v1",
                        "originPolicy":"original_entry_capture","completionLagMs":0,"maxFramesPerStep":2,"maxSegmentObservations":8,
                        "sourceBindings":{"research_source":{"acquisitionNode":"research_acquisition","intervalMs":1000,
                            "origin":{"kind":"admitted_capture_start"},"parameterExtracts":{"snapshot":"/snapshot","digest":"/digest"},
                            "input":{"instrument":{"kind":"trade_instrument_id"},"start":{"kind":"event_start_ms"},
                                "end":{"kind":"event_end_ms"},"origin":{"kind":"origin_start_ms"},"cutoff":{"kind":"as_of_ms"},
                                "interval":{"kind":"interval_ms"},"feed":{"kind":"literal","value":asset.feed()}}}}}}}}
    });
    prepared_request["typedExecution"]["automaticExecution"]["accountHealthRefresh"] = json!({"schemaVersion":"tradeassembly.automatic_account_health_refresh.v1","refreshIntervalMs":60000});
    // Research duration must not decide whether Paper preparation has current
    // provider evidence. Refresh through the same owned read route as Studio;
    // never extend the production freshness limit or rewrite checkedAtMs.
    for instance in ["fixture.broker.v2", "fixture.execution.facts"] {
        let before = restored.runtime().plugins.get_instance(instance).unwrap().unwrap();
        let refreshed = restored.handle_http(
            "POST",
            &format!("/plugins/instances/{instance}/health:refresh"),
            json!({"accountMode":"paper"}),
        );
        assert_eq!(refreshed.status, 200, "{}", refreshed.body);
        let after = restored.runtime().plugins.get_instance(instance).unwrap().unwrap();
        assert_eq!(after["accountRef"], before["accountRef"]);
        assert_eq!(after["health"]["binding"], before["health"]["binding"]);
        assert_eq!(after["health"]["state"], "ready");
        let age = restored.runtime().clock.trusted_now_ms().unwrap()
            - after["health"]["checkedAtMs"].as_i64().unwrap();
        assert!((0..60_000).contains(&age), "Paper requires freshly read provider health");
    }
    let prepared = restored.handle_http(
        "POST",
        "/product/strategy-execution-configs/save",
        prepared_request,
    );
    assert_eq!(prepared.status, 200, "{}", prepared.body);
    assert!(
        prepared.body["body"]["configId"].as_str().is_some(),
        "{}",
        prepared.body
    );
    assert!(restored
        .runtime()
        .storage
        .list_json("execution_order_plan_submissions_v2")
        .unwrap()
        .is_empty());
    let now = restored.runtime().clock.now_ms();
    let date = chrono::DateTime::from_timestamp_millis(now)
        .unwrap()
        .date_naive()
        .to_string();
    let revision = &paper_plan.content.plan.request.capability_graph_revision;
    let calendar = crate::service::data_collections::acquire(
        restored,
        crate::service::data_collections::CollectionCommand {
            scope: scope.clone(),
            capability_graph_revision: revision.clone(),
            acquisition_node: "research_calendar".into(),
            mode: "paper".into(),
            response_schema_ref:
                tradeassembly_plugin_sdk::session_calendar::SESSION_CALENDAR_SCHEMA.into(),
            input: json!({"sessionDate":date}),
        },
        &ctx(&format!("{key}:calendar")),
    )
    .unwrap();
    let schedule = restored.handle_http(
        "POST",
        "/product/strategies/session-schedules/prepare",
        json!({"schedule":crate::service::session_schedules::ScheduleCommand {
            scope:scope.clone(), capability_graph_revision:revision.clone(),mode:"paper".into(),
            trigger_ref:"research_paper".into(), session_date:date,
            calendar_collection_id:calendar.collection_id.clone(),
            execution_calendar_collection_id:calendar.collection_id,
            knowledge_cutoff_ms:restored.runtime().clock.now_ms(),
        }, "idempotencyKey":format!("{key}:schedule")}),
    );
    assert_eq!(schedule.status, 200, "{}", schedule.body);
    let dispatch = json!({"occurrenceId":schedule.body["schedule"]["occurrence"]["occurrenceId"],
        "scope":scope,"capabilityGraphRevision":revision,"mode":"paper",
        "subjects":{"kind":"explicit","instruments":[asset.instrument()]},
        "eventStartMs":start,"eventEndMs":end,"intervalMs":1000,"maxFramesPerStep":2,
        "sourceCapturesBySubject":{(asset.instrument()):{"research_source":paper_capture.capture_id}}});
    assert!(
        dispatch["occurrenceId"].as_str().is_some(),
        "{}",
        schedule.body
    );
    (prepared.body, schedule.body, dispatch)
}

fn prepare_native_held_out_source(
    service: &crate::service::TradeAssemblyService,
    scope: &data_plans::PlanScope,
    bindings: &Value,
    configuration: &crate::backtest_contracts::BacktestConfiguration,
    start: i64,
    end: i64,
    asset: TypedResearchAsset,
) -> String {
    let (plan, capture) =
        typed_research_capture_plan(service, scope, bindings, "backtest", start, end, asset);
    // Preserve the selected strategy and execution assumptions. Only the later
    // market period worsens; the owning backtest must derive the loss itself.
    // Keep the final observations level so the unchanged next-observation
    // limit exit can fill. A still-open trade is not a held-out trade return.
    let snapshot = typed_research_fill_series_with_prices(
        service, scope, &plan, start, end, asset, [100., 110., 90., 80., 80., 80.],
    );
    let source = typed_research_configuration(service, scope, &plan, &capture, &snapshot, asset);
    let mut config = configuration.clone();
    config.dataset = source.dataset;
    config.capability_graph = source.capability_graph;
    let fresh = source.typed_evaluation.unwrap();
    let binding = config.typed_evaluation.as_mut().unwrap();
    binding.plan_revision_id = fresh.plan_revision_id;
    binding.plan_revision_sha256 = fresh.plan_revision_sha256;
    binding.source_captures = fresh.source_captures;
    binding.event_start_ms = fresh.event_start_ms;
    binding.event_end_ms = fresh.event_end_ms;
    binding.as_of_ms = fresh.as_of_ms;
    let created = service.handle_http(
        "POST",
        "/backtests",
        json!({"configuration":config,"idempotencyKey":"held-out-source"}),
    );
    assert_eq!(created.status, 202, "{}", created.body);
    let held_id = created.body["runId"].as_str().unwrap();
    let mut completed = false;
    for index in 0..16 {
        let step = service.handle_http("POST", "/backtests:process", json!({"runId":held_id,"worker":"held-out-owner","idempotencyKey":format!("held-out-step-{index}")}));
        assert!(matches!(step.status, 200 | 202), "{}", step.body);
        if step.body["status"] == "completed" {
            completed = true;
            break;
        }
    }
    assert!(completed, "held-out backtest did not complete");
    held_id.to_string()
}

fn qualify_native_held_out(
    service: &crate::service::TradeAssemblyService,
    scope: &data_plans::PlanScope,
    bindings: &Value,
    training_id: &str,
    start: i64,
    end: i64,
    asset: TypedResearchAsset,
) {
    let training = service
        .runtime()
        .backtests
        .get_manifest(training_id)
        .unwrap()
        .unwrap();
    let held_id = prepare_native_held_out_source(
        service, scope, bindings, &training.content.configuration, start, end, asset,
    );
    let held_id = held_id.as_str();
    let queued = service.handle_http("POST", "/robustness-runs", json!({
        "sourceRunId":training_id,"sourceRunIds":[held_id],"studyKind":"walk_forward",
        "assumptions":{"study":"walk_forward","input":{"windows":[{
            "windowId":"held-out","inSampleSourceRunId":training_id,"outOfSampleSourceRunId":held_id,
            "startSequence":1,"endSequence":12,"inSampleReturns":[],"outOfSampleReturns":[],
            "selectedParameters":{},"evidenceRefs":[]}],"minimumOosReturnRatio":0}},
        "budget":{"maximumSamples":32,"maximumGridPoints":8,"maximumWindows":1,"maximumScenarios":1,"maximumOutputBytes":1000000,"maximumAttempts":1},
        "deterministicSeed":7,"idempotencyKey":"held-out-study"}));
    assert_eq!(queued.status, 202, "{}", queued.body);
    let study_id = queued.body["runId"].as_str().unwrap();
    let processed = service.handle_http(
        "POST",
        "/robustness-runs:process",
        json!({"runId":study_id,"worker":"held-out-report-worker","idempotencyKey":"held-out-process"}),
    );
    let held = service
        .runtime()
        .backtests
        .get_manifest(held_id)
        .unwrap()
        .unwrap();
    write_screen_interface_evidence(
        "typed-held-out",
        "processing.json",
        &json!({"training":training,"heldOut":held,"processed":processed.body}),
    );
    assert_eq!(processed.status, 200, "{}", processed.body);
    assert_eq!(
        processed.body["state"], "completed",
        "held-out processing: {}",
        processed.body
    );

    let report = service.handle_http(
        "GET",
        &format!("/robustness-runs/{study_id}/report"),
        json!({}),
    );
    assert_eq!(report.status, 200, "{}", report.body);
    let output = &report.body["result"]["content"]["output"]["output"];
    assert_eq!(
        output["result"]["windows"].as_array().map(Vec::len),
        Some(1),
        "{}",
        report.body
    );
    let window = &output["result"]["windows"][0];
    assert!(
        window["outOfSampleReturnRatio"]["value"].as_f64().unwrap()
            < window["inSampleReturnRatio"]["value"].as_f64().unwrap(),
        "the retained held-out market must perform worse: {window}"
    );
    let held = service
        .runtime()
        .backtests
        .get_manifest(held_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        training.content.configuration.strategy,
        held.content.configuration.strategy
    );
    assert_ne!(
        training.content.configuration.dataset.dataset_id,
        held.content.configuration.dataset.dataset_id
    );
    write_screen_interface_evidence(
        "typed-held-out",
        "receipt.json",
        &json!({
        "training":training,"heldOut":held,"study":report.body,
        "qualification":"real bounded backtests and durable walk-forward projection with synthetic captured data; not customer-agent, UI or installed-product acceptance"}),
    );
}


// Native publisher preparation for the signed-in batch journey. This changes
// the customer's declared entry threshold, not costs or historical inputs.
fn propose_native_variant(
    service: &crate::service::TradeAssemblyService,
    strategy_id: &str,
    threshold: f64,
) -> Value {
    let builder = service.handle_http(
        "POST",
        "/product/strategies/builder-state",
        json!({"strategyId":strategy_id}),
    );
    assert_eq!(builder.status, 200);
    let result = service.call_mcp_tool("tradeassembly.strategy.draft.propose_patch", json!({
        "strategyId":strategy_id,"expectedDraftHash":builder.body["draft"]["draftHash"],
        "specPatch":[{"op":"replace","path":"/stages/evaluate/substeps/0/config/tradeassembly.data_strategy/entry/right/value","value":threshold}],
        "summary":format!("Review the customer-supplied entry threshold {threshold}"),
        "purpose":"strategy_authoring","idempotencyKey":format!("agent-variant-{threshold}")
    }));
    assert_ne!(result["isError"], true, "{result}");
    let proposal = &result["structuredContent"]["body"]["proposal"];
    assert!(proposal["id"].as_str().is_some(), "{result}");
    assert_eq!(proposal["status"], "pending_review");
    json!({"proposal":proposal,"threshold":threshold,"mcpTool":"tradeassembly.strategy.draft.propose_patch"})
}

fn reviewed_native_version(
    service: &crate::service::TradeAssemblyService,
    strategy_id: &str,
    id: &str,
    threshold: f64,
) -> Value {
    let version = service
        .runtime()
        .storage
        .list_json("strategy_versions")
        .unwrap()
        .into_iter()
        .map(|(_, value)| value)
        .find(|value| value["id"] == id)
        .unwrap();
    assert_eq!(version["strategyId"], strategy_id);
    assert_eq!(version["immutable"], true);
    assert_eq!(
        version["spec"]["stages"]["evaluate"]["substeps"][0]["config"]
            [crate::data_strategy::CONFIG_KEY]["entry"]["right"]["value"],
        json!(threshold)
    );
    version
}

fn prepare_native_variant_batch(
    service: &crate::service::TradeAssemblyService,
    original: &data_plans::PlanScope,
    bindings: &Value,
    configuration: &crate::backtest_contracts::BacktestConfiguration,
    asset: TypedResearchAsset,
    version_ids: &Value,
) -> Value {
    let ids = version_ids.as_array().unwrap();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    let prior = configuration.typed_evaluation.as_ref().unwrap();
    let original_capture = crate::service::data_captures::current(
        service,
        &prior.source_captures["research_source"].capture_id,
    )
    .unwrap();
    let witness = crate::service::data_captures::verified_input_witness(&original_capture).unwrap();
    let cutoff = witness.input["cutoff"].as_i64().unwrap();
    let mut configurations = Vec::new();
    let mut held_out_run_id = None;
    let mut reviewed_paper = None;
    for (index, threshold) in [2.0, 4.0].into_iter().enumerate() {
        let version = reviewed_native_version(
            service,
            &original.strategy_id,
            ids[index].as_str().unwrap(),
            threshold,
        );
        let scope = data_plans::PlanScope {
            strategy_id: original.strategy_id.clone(),
            strategy_version_id: version["id"].as_str().unwrap().into(),
            strategy_spec_hash: version["specHash"].as_str().unwrap().into(),
        };
        assert_ne!(scope.strategy_version_id, original.strategy_version_id);
        let (plan, capture) = typed_research_capture_plan_at(
            service,
            &scope,
            bindings,
            "backtest",
            prior.event_start_ms,
            prior.event_end_ms,
            asset,
            cutoff,
        );
        assert_eq!(
            crate::service::data_captures::verified_input_witness(&capture)
                .unwrap()
                .input,
            witness.input
        );
        assert_eq!(
            capture.payload_sha256, original_capture.payload_sha256,
            "reviewed variants must use the same retained input bytes"
        );
        assert!(capture.acquisition_response.observed_at_ms >= cutoff);
        let mut next = configuration.clone();
        next.strategy.strategy_version_id = scope.strategy_version_id.clone();
        next.strategy.strategy_spec_hash = scope.strategy_spec_hash.clone();
        next.capability_graph.revision_id =
            plan.content.plan.request.capability_graph_revision.clone();
        next.capability_graph.graph_fingerprint =
            plan.content.plan.capability_graph_fingerprint.clone();
        let binding = next.typed_evaluation.as_mut().unwrap();
        binding.plan_revision_id = plan.revision_id;
        binding.plan_revision_sha256 = plan.revision_sha256;
        let pin = binding.source_captures.get_mut("research_source").unwrap();
        pin.capture_id = capture.capture_id;
        pin.receipt_sha256 = capture.receipt_sha256;
        if index == 0 {
            held_out_run_id = Some(prepare_native_held_out_source(
                service, &scope, bindings, &next,
                prior.event_end_ms, prior.event_end_ms + 6000, asset,
            ));
            reviewed_paper = Some(prepare_native_research_paper(
                service, &scope, bindings, prior.event_start_ms, prior.event_end_ms,
                asset, "native-reviewed-paper",
            ));
        }
        configurations.push(next);
    }
    // The shared retrospective knowledge cutoff follows both actual acquisitions.
    let common_as_of = service.runtime().clock.trusted_now_ms().unwrap();
    let requests: Vec<Value> = configurations
        .into_iter()
        .map(|mut configuration| {
            configuration.typed_evaluation.as_mut().unwrap().as_of_ms = common_as_of;
            json!({"configuration":configuration})
        })
        .collect();
    let created = service.handle_http(
        "POST",
        "/backtest-batches",
        json!({
            "requests":requests,"idempotencyKey":"native-reviewed-variants"
        }),
    );
    assert_eq!(created.status, 200, "{}", created.body);
    assert_eq!(created.body["state"], "queued");
    assert!(created.body["cases"]
        .as_array()
        .unwrap()
        .iter()
        .all(|case| case["run"]["status"] == "not_started"));
    write_screen_interface_evidence("typed_policy_research", "variant-batch.json", &created.body);
    let mut result = created.body;
    result["heldOutRunId"] = json!(held_out_run_id.unwrap());
    result["heldOutVersionId"] = ids[0].clone();
    let (prepared, schedule, dispatch) = reviewed_paper.unwrap();
    result["paperConfigId"] = prepared["body"]["configId"].clone();
    result["paperSchedule"] = schedule;
    result["dispatchTemplate"] = dispatch;
    result
}
