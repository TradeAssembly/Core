//! Atomic host-supplied Paper capacity, independent of commercial providers.
use super::*;
const NS: &str = "execution_capacity_v1";

pub(super) fn reserve(
    service: &TradeAssemblyService,
    config: &Value,
    body: &Value,
    writes: &mut Vec<StorageWrite>,
    expectations: &mut Vec<StorageExpectation>,
) -> Result<(), String> {
    if config["mode"] != "paper" {
        return Ok(());
    }
    let runtime = service.runtime();
    let Some(policy) = &runtime.execution_capacity else {
        return Ok(());
    };
    let owner = service
        .invocation_owner()
        .ok_or("execution_capacity_owner_required")?;
    let Some(maximum) = policy.maximum_active_paper(&owner)? else {
        return Ok(());
    };
    let key =
        hash_value(&serde_json::to_value(&owner).map_err(|_| "execution_capacity_owner_invalid")?);
    let old = runtime.storage.get_json(NS, &key)?;
    let generation = match &old {
        None => 0,
        Some(value) => value["generation"]
            .as_u64()
            .ok_or("execution_capacity_state_invalid")?,
    };
    let mut active = 0u64;
    for (id, run) in runtime.storage.list_json(RUNS_NS)? {
        if run["mode"] != "paper" {
            continue;
        }
        let activation = run["activationId"]
            .as_str()
            .ok_or("execution_capacity_run_invalid")?;
        let scope = runtime
            .object_authorization
            .scope("execution_activation", activation)?
            .ok_or("execution_capacity_run_owner_missing")?;
        if scope.owner != owner {
            continue;
        }
        // A paused deployment still occupies its slot. Only terminal Stop releases it.
        if run["state"] != "stopped" {
            active = active.checked_add(1).ok_or("execution_capacity_overflow")?;
        }
        expectations.push(StorageExpectation::new(RUNS_NS, id, Some(run)));
    }
    if active >= maximum {
        return Err("execution_capacity_reached".into());
    }
    let generation = generation
        .checked_add(1)
        .ok_or("execution_capacity_overflow")?;
    expectations.push(StorageExpectation::new(NS, &key, old));
    writes.push(StorageWrite::new(
        NS,
        key,
        json!({"generation":generation}),
        control_side_effect_context(body, "execution-capacity"),
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    struct One;
    impl crate::ports::ExecutionCapacityPort for One {
        fn maximum_active_paper(
            &self,
            _: &crate::ports::ObjectOwner,
        ) -> Result<Option<u64>, String> {
            Ok(Some(1))
        }
    }
    #[test]
    fn competing_paper_starts_commit_one_slot_and_terminal_stop_releases_it() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("capacity.sqlite");
        let db = db.to_str().unwrap();
        let mut runtime = crate::adapters::local::test_runtime(db);
        runtime.execution_capacity = Some(Arc::new(One));
        let service = TradeAssemblyService::from_runtime(db, runtime).for_authenticated_invocation(
            "fixture",
            "capacity-owner",
            None,
            None,
        );
        let config = json!({"mode":"paper"});
        let body = json!({"idempotencyKey":"capacity-race"});
        let mut candidates = vec![];
        for activation in ["one", "two"] {
            service
                .bind_owned_object("execution_activation", activation)
                .unwrap();
            let mut writes = vec![];
            let mut expectations = vec![];
            reserve(&service, &config, &body, &mut writes, &mut expectations).unwrap();
            writes.push(StorageWrite::new(
                RUNS_NS,
                format!("run_{activation}"),
                json!({"activationId":activation,"mode":"paper","state":"active"}),
                control_side_effect_context(&body, activation),
            ));
            candidates.push((writes, expectations));
        }
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = candidates
            .into_iter()
            .map(|(writes, expectations)| {
                let storage = service.runtime().storage.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    storage.put_json_batch(&writes, &expectations).unwrap()
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(
            results
                .iter()
                .filter(|r| **r == ComparePutOutcome::Updated)
                .count(),
            1
        );
        assert_eq!(
            service.runtime().storage.list_json(RUNS_NS).unwrap().len(),
            1
        );
        let mut writes = vec![];
        let mut expectations = vec![];
        assert_eq!(
            reserve(&service, &config, &body, &mut writes, &mut expectations).unwrap_err(),
            "execution_capacity_reached"
        );
        let (id, mut run) = service
            .runtime()
            .storage
            .list_json(RUNS_NS)
            .unwrap()
            .remove(0);
        run["state"] = json!("paused");
        service
            .runtime()
            .storage
            .put_json(
                RUNS_NS,
                &id,
                run.clone(),
                &control_side_effect_context(&body, "pause"),
            )
            .unwrap();
        assert!(reserve(&service, &config, &body, &mut vec![], &mut vec![]).is_err());
        run["state"] = json!("stopped");
        service
            .runtime()
            .storage
            .put_json(
                RUNS_NS,
                &id,
                run,
                &control_side_effect_context(&body, "stop"),
            )
            .unwrap();
        assert!(reserve(&service, &config, &body, &mut vec![], &mut vec![]).is_ok());
        let standalone =
            TradeAssemblyService::from_runtime(db, crate::adapters::local::test_runtime(db));
        assert!(reserve(&standalone, &config, &body, &mut vec![], &mut vec![]).is_ok());
    }
}
