// Copyright (c) 2026 OptionLab LLC. All rights reserved.

use serde_json::{json, Value};
use tradeassembly_runtime::ports::{
    AuthorityContext, IdempotencyKey, ObjectOwner, ObjectScope, SideEffectContext,
};
use tradeassembly_runtime::service::TradeAssemblyService;

fn service_pair() -> (
    TradeAssemblyService,
    TradeAssemblyService,
    TradeAssemblyService,
) {
    let db = tempfile::Builder::new()
        .prefix("tradeassembly-object-authorization-execution-")
        .suffix(".db")
        .tempfile()
        .expect("temporary database")
        .into_temp_path()
        .keep()
        .expect("keep database");
    let base =
        TradeAssemblyService::test_local_with_explicit_execution_driver(db.to_string_lossy());
    let alice = base.for_authenticated_invocation(
        "https://issuer-a.example",
        "alice",
        None,
        Some("Alice".to_string()),
    );
    let bob = base.for_authenticated_invocation(
        "https://issuer-b.example",
        "bob",
        None,
        Some("Bob".to_string()),
    );
    (base, alice, bob)
}

fn bind_default_strategy(service: &TradeAssemblyService) {
    let owner = ObjectOwner {
        issuer: "https://issuer-a.example".to_string(),
        subject: "alice".to_string(),
        tenant_ref: "personal:https://issuer-a.example:alice".to_string(),
    };
    let context = SideEffectContext::new(
        AuthorityContext::local_cli(),
        IdempotencyKey::new("object-scope:execution-test").expect("idempotency key"),
    );
    service
        .runtime()
        .object_authorization
        .bind(
            &ObjectScope {
                object_type: "strategy".to_string(),
                object_id: "strat_local_btc_demo".to_string(),
                owner,
                parent_type: None,
                parent_id: None,
            },
            &context,
        )
        .expect("bind default strategy");
}

fn save_config(service: &TradeAssemblyService, strategy_id: &str) -> String {
    let response = service.handle_http(
        "POST",
        "/product/strategy-execution-configs/save",
        json!({
            "strategyId": strategy_id,
            "providerRef": "sim",
            "mode": "paper",
            "riskLimits": {"max_notional": 25.0, "max_order_quantity": 0.0003},
        }),
    );
    assert_eq!(response.status, 200, "{:?}", response.body);
    response.body["body"]["configId"]
        .as_str()
        .expect("config id")
        .to_string()
}

fn unavailable(value: &Value) {
    let value = value.get("body").unwrap_or(value);
    assert_eq!(value["error"]["code"], "object_not_available", "{value:?}");
}

#[test]
fn execution_configuration_activation_and_workspace_are_owner_scoped() {
    let (base, alice, bob) = service_pair();
    bind_default_strategy(&alice);
    let config_id = save_config(&alice, "strat_local_btc_demo");

    let commands_before = base.control_plane_commands().len();
    let foreign_config = bob.handle_http(
        "POST",
        "/product/strategy-execution-configs/activation-readiness",
        json!({"configId": config_id}),
    );
    unavailable(&foreign_config.body);
    assert_eq!(base.control_plane_commands().len(), commands_before);

    let foreign_activation = bob.handle_http(
        "POST",
        "/product/strategy-execution-activations/activate",
        json!({"configId": config_id, "idempotencyKey": "bob-activation"}),
    );
    unavailable(&foreign_activation.body);
    assert_eq!(base.control_plane_commands().len(), commands_before);
    assert!(base
        .runtime()
        .storage
        .list_json("execution_runs")
        .expect("execution runs")
        .is_empty());

    let activation = alice.handle_http(
        "POST",
        "/product/strategy-execution-activations/activate",
        json!({
            "configId": config_id,
            "idempotencyKey": "alice-activation",
            "acknowledgementIds": ["user_logic", "user_risk", "no_advice"],
        }),
    );
    assert_eq!(activation.status, 200, "{:?}", activation.body);
    let activation_id = activation.body["body"]["activationId"]
        .as_str()
        .expect("activation id")
        .to_string();

    let owner_workspace = alice.handle_http(
        "POST",
        "/product/strategies/execution-workspace",
        json!({"strategyId": "strat_local_btc_demo", "activationId": activation_id}),
    );
    assert_eq!(
        owner_workspace.body["selectedActivationId"], activation_id,
        "{:?}",
        owner_workspace.body
    );
    let owner_control = alice.handle_http(
        "POST",
        "/product/strategy-execution-activations/control",
        json!({"activationId": activation_id, "action": "pause_entries"}),
    );
    assert_eq!(owner_control.status, 200, "{:?}", owner_control.body);
    assert_eq!(
        owner_control.body["body"]["state"], "paused",
        "{:?}",
        owner_control.body
    );

    let foreign_workspace = bob.handle_http(
        "POST",
        "/product/strategies/execution-workspace",
        json!({"strategyId": "strat_local_btc_demo", "activationId": activation_id}),
    );
    unavailable(&foreign_workspace.body);
    let rendered = serde_json::to_string(&foreign_workspace.body).expect("serialize response");
    assert!(!rendered.contains("strat_local_btc_demo"));
    assert!(!rendered.contains("alice-activation"));
}

#[test]
fn execution_evidence_journal_and_export_refs_do_not_cross_principals() {
    let (_base, alice, bob) = service_pair();
    bind_default_strategy(&alice);
    let config_id = save_config(&alice, "strat_local_btc_demo");
    let activation = alice.handle_http(
        "POST",
        "/product/strategy-execution-activations/activate",
        json!({
            "configId": config_id,
            "idempotencyKey": "alice-evidence-activation",
            "acknowledgementIds": ["user_logic", "user_risk", "no_advice"],
        }),
    );
    assert_eq!(activation.status, 200, "{:?}", activation.body);
    let activation_id = activation.body["body"]["activationId"]
        .as_str()
        .expect("activation id")
        .to_string();

    let owner = alice.handle_http(
        "POST",
        "/product/strategies/execution-workspace",
        json!({"strategyId": "strat_local_btc_demo", "activationId": activation_id}),
    );
    assert!(owner.body["execution"]["evidence"]["exports"].is_array());
    assert!(owner.body["journal"].is_object());

    let context = SideEffectContext::new(
        AuthorityContext::local_cli(),
        IdempotencyKey::new("object-scope:run-center-fixture").expect("idempotency key"),
    );
    for (namespace, key, value) in [
        (
            "scheduler_state",
            "current",
            json!({
                "running": true,
                "state": "running",
                "lastTick": {"activationId": activation_id, "status": "completed"},
            }),
        ),
        (
            "risk_reservations",
            "owner-order",
            json!({"id": "owner-reservation", "activation_id": activation_id, "status": "reserved"}),
        ),
        (
            "positions",
            "owner-position",
            json!({"id": "owner-position", "activation_id": activation_id, "status": "open"}),
        ),
    ] {
        alice
            .runtime()
            .storage
            .put_json(namespace, key, value, &context)
            .expect("store owner evidence");
    }
    let owner_center = alice.handle_http("POST", "/product/run-center", json!({}));
    assert_eq!(
        owner_center.body["scheduler"]["lastTick"]["activationId"],
        activation_id
    );
    assert_eq!(owner_center.body["openRisk"]["activeCount"], 1);
    assert_eq!(owner_center.body["positions"][0]["id"], "owner-position");
    assert_eq!(
        owner_center.body["execution"]["journal"]["totals"]["openTrades"],
        1
    );

    let foreign_center = bob.handle_http("POST", "/product/run-center", json!({}));
    assert_eq!(foreign_center.body["scheduler"]["state"], "idle");
    assert_eq!(foreign_center.body["openRisk"]["activeCount"], 0);
    assert_eq!(foreign_center.body["positions"], json!([]));
    assert_eq!(foreign_center.body["activationMatrix"], json!([]));
    assert_eq!(
        foreign_center.body["execution"]["journal"]["totals"]["openTrades"],
        0
    );
    let rendered_center = serde_json::to_string(&foreign_center.body).expect("serialize center");
    assert!(!rendered_center.contains(&activation_id));
    assert!(!rendered_center.contains(&config_id));
    assert!(!rendered_center.contains("tradeassembly://execution/"));

    let foreign_control = bob.handle_http(
        "POST",
        "/product/strategy-execution-activations/control",
        json!({"activationId": activation_id, "action": "pause_entries"}),
    );
    unavailable(&foreign_control.body);

    let owner_deactivate = alice.handle_http(
        "POST",
        "/product/strategy-execution-activations/deactivate",
        json!({"activationId": activation_id}),
    );
    assert_eq!(owner_deactivate.status, 200, "{:?}", owner_deactivate.body);
    assert_eq!(owner_deactivate.body["body"]["status"], "deactivated");
}

#[test]
fn desktop_capacity_races_http_and_mcp_then_preserves_controls_after_downgrade() {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };
    use tradeassembly_runtime::ports::ExecutionCapacityPort;
    struct Capacity {
        paid: AtomicBool,
        first_starts: AtomicUsize,
    }
    impl ExecutionCapacityPort for Capacity {
        fn maximum_active_paper(&self, _: &ObjectOwner) -> Result<Option<u64>, String> {
            if self.first_starts.fetch_add(1, Ordering::SeqCst) < 2 {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while self.first_starts.load(Ordering::SeqCst) < 2 {
                    if std::time::Instant::now() >= deadline {
                        return Err("capacity_race_peer_did_not_reach_reservation".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            Ok(if self.paid.load(Ordering::SeqCst) {
                None
            } else {
                Some(1)
            })
        }
    }
    let capacity = Arc::new(Capacity {
        paid: AtomicBool::new(false),
        first_starts: AtomicUsize::new(0),
    });
    let db = tempfile::NamedTempFile::new()
        .unwrap()
        .into_temp_path()
        .keep()
        .unwrap();
    let base = TradeAssemblyService::test_local_with_explicit_execution_adapter(
        db.to_string_lossy(),
        |runtime| {
            runtime.execution_capacity = Some(capacity.clone());
        },
    );
    let owner = base.for_authenticated_invocation("https://issuer-a.example", "alice", None, None);
    bind_default_strategy(&owner);
    let config_id = save_config(&owner, "strat_local_btc_demo");
    let request = |key: &str| json!({"configId":config_id,"idempotencyKey":key,"acknowledgementIds":["user_logic","user_risk","no_advice"]});
    let http_request = request("capacity-http");
    let mcp_request = request("capacity-mcp");
    let invoke = |service: &TradeAssemblyService, mcp: bool, body: Value| -> Value {
        if mcp {
            let result = service.call_mcp_tool(
                "tradeassembly.execution.activate",
                json!({
                    "config_id":body["configId"], "idempotency_key":body["idempotencyKey"],
                    "acknowledgement_ids":body["acknowledgementIds"],
                }),
            );
            result.get("structuredContent").cloned().unwrap_or(result)
        } else {
            service
                .handle_http(
                    "POST",
                    "/product/strategy-execution-activations/activate",
                    body,
                )
                .body
        }
    };
    let http_owner = owner.clone();
    let http_body = http_request.clone();
    let http = std::thread::spawn(move || invoke(&http_owner, false, http_body));
    let mcp_owner = owner.clone();
    let mcp_body = mcp_request.clone();
    let mcp = std::thread::spawn(move || invoke(&mcp_owner, true, mcp_body));
    let results = [http.join().unwrap(), mcp.join().unwrap()];
    let successful: Vec<_> = results
        .iter()
        .enumerate()
        .filter(|(_, response)| response["body"]["activationId"].is_string())
        .collect();
    assert_eq!(successful.len(), 1, "{results:#?}");
    assert_eq!(
        base.runtime()
            .storage
            .list_json("execution_runs")
            .unwrap()
            .len(),
        1
    );
    let (winner, result) = successful[0];
    let first_id = result["body"]["activationId"].as_str().unwrap().to_owned();
    let replay = invoke(
        &owner,
        winner == 1,
        if winner == 1 {
            mcp_request
        } else {
            http_request
        },
    );
    assert_eq!(replay["body"]["activationId"], first_id, "{replay:#}");
    assert_eq!(
        base.runtime()
            .storage
            .list_json("execution_runs")
            .unwrap()
            .len(),
        1,
        "lost response cannot consume another slot"
    );

    let pause = owner.handle_http(
        "POST",
        "/product/strategy-execution-activations/control",
        json!({"activationId":first_id,"action":"pause_entries","idempotencyKey":"capacity-pause"}),
    );
    assert_eq!(pause.body["body"]["state"], "paused", "{:#}", pause.body);
    let refused = invoke(&owner, false, request("capacity-while-paused"));
    assert!(
        !refused["body"]["activationId"].is_string(),
        "paused still occupies the Free slot"
    );
    assert_eq!(
        base.runtime()
            .storage
            .list_json("execution_runs")
            .unwrap()
            .len(),
        1
    );

    capacity.paid.store(true, Ordering::SeqCst);
    let second = invoke(&owner, true, request("capacity-paid-second"));
    let second_id = second["body"]["activationId"]
        .as_str()
        .unwrap_or_else(|| panic!("{second:#}"))
        .to_owned();
    assert_ne!(second_id, first_id);
    assert_eq!(
        base.runtime()
            .storage
            .list_json("execution_runs")
            .unwrap()
            .len(),
        2
    );
    capacity.paid.store(false, Ordering::SeqCst);
    let reopened = TradeAssemblyService::test_local_with_explicit_execution_adapter(
        db.to_string_lossy(),
        |runtime| {
            runtime.execution_capacity = Some(capacity.clone());
        },
    )
    .for_authenticated_invocation("https://issuer-a.example", "alice", None, None);
    let refused = invoke(&reopened, true, request("capacity-downgraded-third"));
    assert!(!refused["body"]["activationId"].is_string(), "{refused:#}");
    assert_eq!(
        reopened
            .runtime()
            .storage
            .list_json("execution_runs")
            .unwrap()
            .len(),
        2
    );
    for (index, activation) in [first_id, second_id].iter().enumerate() {
        let control = json!({"activationId":activation,"action":"stop","idempotencyKey":format!("capacity-stop-{index}")});
        let stopped = reopened.handle_http(
            "POST",
            "/product/strategy-execution-activations/control",
            control.clone(),
        );
        assert_eq!(
            stopped.body["body"]["state"], "stopped",
            "{:#}",
            stopped.body
        );
        let replay = reopened.handle_http(
            "POST",
            "/product/strategy-execution-activations/control",
            control,
        );
        assert_eq!(replay.body["body"]["state"], "stopped", "{:#}", replay.body);
    }
    let next = invoke(&reopened, false, request("capacity-free-after-stop"));
    assert!(next["body"]["activationId"].is_string(), "{next:#}");
    let active = reopened
        .runtime()
        .storage
        .list_json("execution_runs")
        .unwrap()
        .into_iter()
        .filter(|(_, run)| run["state"] != "stopped")
        .count();
    assert_eq!(active, 1);
}
