// Copyright (c) 2026 OptionLab LLC. All rights reserved.
//! A durable admission survives retries, restart and a later host-policy change.
//! Reserving an admission and advancing usage is one atomic storage operation.
use super::{ServiceResponse, TradeAssemblyService};
use crate::backtest_contracts::canonical_hash;
use crate::ports::{
    AuthorityContext, ComparePutOutcome, IdempotencyKey, ResearchAdmissionKind, SideEffectContext,
    StorageExpectation, StorageWrite,
};
use serde_json::{json, Value};

const ADMISSIONS: &str = "research_admissions_v1";
const USAGE: &str = "research_usage_v1";

fn hash(value: &Value) -> Result<String, String> {
    canonical_hash(value, "research_admission_encoding_invalid")
}

pub(super) fn reserve(
    service: &TradeAssemblyService,
    kind: ResearchAdmissionKind,
    identity: &str,
    manifest_hash: &str,
) -> Result<(), String> {
    let runtime = service.runtime();
    let Some(policy) = &runtime.research_capacity else {
        return Ok(());
    };
    let owner = service
        .invocation_owner()
        .ok_or("research_admission_owner_required")?;
    if identity.is_empty() || manifest_hash.is_empty() {
        return Err("research_admission_identity_required".into());
    }
    let usage_key = hash(&json!([owner, kind]))?;
    let admission_key = hash(&json!([owner, kind, identity]))?;
    let admission = json!({"schema":"research-admission.v1", "owner":owner,
        "kind":kind, "identity":identity, "manifestHash":manifest_hash});
    if let Some(existing) = runtime.storage.get_json(ADMISSIONS, &admission_key)? {
        return if existing == admission {
            Ok(())
        } else {
            Err("research_admission_conflict".into())
        };
    }
    // Only a new start needs fresh host authority. Existing admissions continue
    // even if the host is unavailable or its current allowance is lower.
    let maximum = policy.maximum_starts(&owner, kind)?;
    let previous = runtime.storage.get_json(USAGE, &usage_key)?;
    let used = match &previous {
        None => 0,
        Some(value) => value["starts"]
            .as_u64()
            .ok_or("research_admission_usage_invalid")?,
    };
    if maximum.is_some_and(|maximum| used >= maximum) {
        if runtime.storage.get_json(ADMISSIONS, &admission_key)? == Some(admission) {
            return Ok(());
        }
        return Err("research_capacity_reached".into());
    }
    let starts = used.checked_add(1).ok_or("research_admission_overflow")?;
    let context = SideEffectContext::new(
        AuthorityContext::local_cli(),
        IdempotencyKey::new(format!("research-admission:{admission_key}"))?,
    );
    let result = runtime.storage.put_json_batch(
        &[
            StorageWrite::new(
                ADMISSIONS,
                &admission_key,
                admission.clone(),
                context.clone(),
            ),
            StorageWrite::new(USAGE, &usage_key, json!({"starts":starts}), context),
        ],
        &[
            StorageExpectation::new(ADMISSIONS, &admission_key, None),
            StorageExpectation::new(USAGE, &usage_key, previous),
        ],
    )?;
    if result == ComparePutOutcome::Updated {
        return Ok(());
    }
    // A concurrent retry of this exact identity is success, not another start.
    if runtime.storage.get_json(ADMISSIONS, &admission_key)? == Some(admission) {
        Ok(())
    } else {
        Err("research_admission_contention".into())
    }
}

/// These decisions may change without changing the requested research identity.
/// Do not retain them as terminal command outcomes or force a new request key.
pub(super) fn refusal(code: &str) -> ServiceResponse {
    if matches!(
        code,
        "research_capacity_reached" | "research_admission_contention"
    ) {
        ServiceResponse {
            status: 503,
            body: json!({"detail":code,"error":{"code":code,"retryable":true}}),
        }
    } else {
        ServiceResponse::conflict(code)
    }
}

/// Read-only owner projection. A failed lookup is not an unlimited allowance.
pub(super) fn status(service: &TradeAssemblyService, kind: ResearchAdmissionKind) -> Value {
    let runtime = service.runtime();
    let Some(policy) = &runtime.research_capacity else {
        return json!({"state":"unrestricted","kind":kind});
    };
    let read = || -> Result<Value, String> {
        let owner = service
            .invocation_owner()
            .ok_or("research_admission_owner_required")?;
        let key = hash(&json!([owner, kind]))?;
        let maximum = policy.maximum_starts(&owner, kind)?;
        let used = match runtime.storage.get_json(USAGE, &key)? {
            None => 0,
            Some(value) => value["starts"]
                .as_u64()
                .ok_or("research_admission_usage_invalid")?,
        };
        Ok(
            json!({"state":if maximum.is_some() {"limited"} else {"unlimited"},
            "kind":kind,"usedStarts":used,"maximumStarts":maximum,
            "remainingStarts":maximum.map(|maximum| maximum.saturating_sub(used))}),
        )
    };
    read().unwrap_or_else(|_| json!({"state":"unavailable","kind":kind}))
}

pub(super) fn admitted(
    service: &TradeAssemblyService,
    kind: ResearchAdmissionKind,
    identity: &str,
    manifest_hash: &str,
) -> Result<bool, String> {
    let runtime = service.runtime();
    if runtime.research_capacity.is_none() {
        return Ok(false);
    }
    let owner = service
        .invocation_owner()
        .ok_or("research_admission_owner_required")?;
    let key = hash(&json!([owner, kind, identity]))?;
    let expected = json!({"schema":"research-admission.v1", "owner":owner,
        "kind":kind,"identity":identity,"manifestHash":manifest_hash});
    match runtime.storage.get_json(ADMISSIONS, &key)? {
        None => Ok(false),
        Some(value) if value == expected => Ok(true),
        Some(_) => Err("research_admission_conflict".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{ObjectOwner, ResearchCapacityPort};
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Barrier,
    };

    struct Limit(AtomicU64);
    impl ResearchCapacityPort for Limit {
        fn maximum_starts(
            &self,
            _: &ObjectOwner,
            _: ResearchAdmissionKind,
        ) -> Result<Option<u64>, String> {
            Ok(Some(self.0.load(Ordering::SeqCst)))
        }
    }
    fn service(db: &str, limit: Arc<Limit>, owner: &str) -> TradeAssemblyService {
        let mut runtime = crate::adapters::local::test_runtime(db);
        runtime.research_capacity = Some(limit);
        TradeAssemblyService::from_runtime(db, runtime)
            .for_authenticated_invocation("fixture", owner, None, None)
    }
    const BATCH: ResearchAdmissionKind = ResearchAdmissionKind::VariantBatch;

    #[test]
    fn admissions_survive_restart_downgrade_and_do_not_cross_owner_or_kind() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("research.sqlite");
        let db = path.to_str().unwrap();
        let limit = Arc::new(Limit(AtomicU64::new(1)));
        {
            let alice = service(db, limit.clone(), "alice");
            assert_eq!(status(&alice, BATCH)["remainingStarts"], 1);
            assert!(!admitted(&alice, BATCH, "first", "manifest-a").unwrap());
            reserve(&alice, BATCH, "first", "manifest-a").unwrap();
            reserve(&alice, BATCH, "first", "manifest-a").unwrap();
            assert_eq!(
                reserve(&alice, BATCH, "first", "changed").unwrap_err(),
                "research_admission_conflict"
            );
            assert_eq!(
                reserve(&alice, BATCH, "second", "manifest-b").unwrap_err(),
                "research_capacity_reached"
            );
            reserve(
                &alice,
                ResearchAdmissionKind::RobustnessStudy,
                "study",
                "manifest-c",
            )
            .unwrap();
        }
        let alice = service(db, limit.clone(), "alice");
        limit.0.store(0, Ordering::SeqCst);
        reserve(&alice, BATCH, "first", "manifest-a").unwrap();
        assert!(admitted(&alice, BATCH, "first", "manifest-a").unwrap());
        assert_eq!(status(&alice, BATCH)["usedStarts"], 1);
        assert_eq!(status(&alice, BATCH)["remainingStarts"], 0);
        assert_eq!(
            reserve(&alice, BATCH, "second", "manifest-b").unwrap_err(),
            "research_capacity_reached"
        );
        drop(alice);
        limit.0.store(1, Ordering::SeqCst);
        let bob = service(db, limit, "bob");
        assert_eq!(status(&bob, BATCH)["usedStarts"], 0);
        assert!(!admitted(&bob, BATCH, "first", "manifest-a").unwrap());
        reserve(&bob, BATCH, "first", "manifest-b").unwrap();
        assert_eq!(
            bob.runtime().storage.list_json(ADMISSIONS).unwrap().len(),
            3
        );
    }

    #[test]
    fn concurrent_distinct_starts_admit_exactly_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("research.sqlite");
        let limit = Arc::new(Limit(AtomicU64::new(1)));
        let service = Arc::new(service(path.to_str().unwrap(), limit, "alice"));
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = ["one", "two"]
            .into_iter()
            .map(|identity| {
                let service = service.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    reserve(&service, BATCH, identity, "manifest")
                })
            })
            .collect();
        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            service
                .runtime()
                .storage
                .list_json(ADMISSIONS)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            service.runtime().storage.list_json(USAGE).unwrap()[0].1["starts"],
            1
        );
    }

    #[test]
    fn standalone_research_needs_no_host_or_owner() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("standalone.sqlite");
        let db = path.to_str().unwrap();
        let service =
            TradeAssemblyService::from_runtime(db, crate::adapters::local::test_runtime(db));
        assert_eq!(status(&service, BATCH)["state"], "unrestricted");
        reserve(&service, BATCH, "one", "manifest").unwrap();
        reserve(&service, BATCH, "two", "manifest").unwrap();
        assert!(service
            .runtime()
            .storage
            .list_json(USAGE)
            .unwrap()
            .is_empty());
    }
}
