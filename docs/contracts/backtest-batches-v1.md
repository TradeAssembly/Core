# Reviewed variant batches v1

A batch executes two to five explicitly selected, published strategy versions.
It does not generate or publish variants, choose parameters, enable unbound
variable overrides, or activate a Paper deployment. The bound follows the
current comparison contract; it is not a subscription allowance.

## Authority and admission

`POST /backtest-batches` accepts `requests` (ordinary backtest requests) and an
`idempotencyKey`. Core applies the owning backtest preparation to every request
before admitting any child. Every request must name an exact saved version; the
ordinary latest-version fallback is unavailable. Request-only `evaluationEpoch`
and `authorityContext` overrides (including snake-case aliases) are rejected
before admission because they are not part of the persisted configuration.
Versions must be distinct and belong to the same
owned strategy. Dataset, input clocks, capital, costs, execution and other
assumptions must match. Different version-specific capture identities require
identical verified payloads and pinned provider operations. A changed request
under the same owner's strategy/key is a conflict, not a new batch.

Core stores the complete immutable configurations and their integrity binding
before returning the batch identity. This admits a plan, not completed results.
No child backtests exist until processing begins. Core retains its standalone
capability; Desktop research allowance enforcement belongs at its host boundary.
This API alone does not establish that Desktop admission is implemented.

## Processing and recovery

`POST /backtest-batches/{batch_id}/process` performs one bounded action: admit
one missing child or advance one existing child through its owning queue. Child
identities derive from the saved batch and case index. Duplicate calls cannot
create another case; a repeated processing call may advance the next step.
Concurrent evaluation uses the existing backtest queue leases and fencing.
A saved child's manifest must match the reviewed configuration before use.

`GET /backtest-batches/{batch_id}` returns the immutable manifest and child
outcomes. `GET /backtest-batches` takes `strategyId` and lists only that caller's
visible batches. Restart uses these records; no client-memory plan is required.
The aggregate state is queued, running, completed, failed or canceled. Failed
or canceled children stop batch advancement. Use the owning child's existing
read/retry/cancel operations; do not create a replacement batch to conceal a
failed case. The batch does not control any Paper deployment.

GraphQL exposes `CreateBacktestBatch`, `BacktestBatches`, `BacktestBatch` and
`ProcessBacktestBatch`. MCP exposes `tradeassembly.backtest.batch.create`,
`.list`, `.get` and `.process`. Creation uses `requests` and `idempotency_key`;
reads and processing use `batch_id`, and listing uses `strategy_id`. All surfaces
retain invocation identity and delegate to the same owning implementation.

## Required evidence

The owning backtest lifecycle suite covers persisted creation without child
admission, exact retry/conflict behavior, process restart, one durable result
per case, shared-input refusal, duplicate-version refusal and foreign-owner
refusal across HTTP, GraphQL and MCP. Typed capture comparability, customer-agent
variant review, Studio controls and allowance enforcement require separate
workflow evidence; these unit/integration cases do not qualify those outcomes.

## Optional host research admission

A host may provide a `ResearchCapacityPort`. Standalone runtimes leave it absent
and retain unrestricted local research. Saving a batch does not consume a start.
Its first processing request reserves a durable owner/kind/identity admission
bound to the immutable manifest and atomically increments owner usage. A retry
of that identity reuses the admission; a changed manifest conflicts. Concurrent
starts cannot each consume the final allowance. Usage includes admitted starts
under unlimited policy so a later reduced policy has an accurate count.

Already admitted work continues without a new host decision after restart,
outage or downgrade. A new start obtains current host authority. Robustness
creation uses the same admission mechanism with its own study kind and request
hash. Ordinary individual backtests are unchanged. This Core boundary supplies
no product price or commercial limit; Desktop policy, allowance presentation,
and exact installed acceptance remain separate requirements.

Local hosts configure `researchCapacity` (or the JSON environment value
`TRADEASSEMBLY_RESEARCH_CAPACITY_POLICY`) with a loopback URL, protected
`credentialRef`, `fallbackMaximumBatches` and `fallbackMaximumStudies`.
The adapter uses the existing bounded, no-proxy, no-redirect host transport.
`tradeassembly.host-research-capacity.v1` requests and replies bind the owner,
nonce and research kind; replies must contain explicit `maximumStarts` (a
nonnegative count or null for verified unlimited access). Missing, malformed,
foreign, stale-nonce or unavailable responses use the configured finite
fallback for that kind. Configuring this policy on a nonlocal profile fails.
No URL, credential or product entitlement is included in the public runtime
summary; only whether the optional policy is configured is reported.

Batch and robustness list responses expose an owner-scoped `capacity` projection
with its research kind, state, starts used, maximum and remaining starts. No host
policy is explicitly `unrestricted`; failed reads are `unavailable`, never an
invented unlimited allowance. Batch detail also exposes `admitted`, verified
against that batch's immutable manifest. These are review evidence, not permits:
new processing/creation still checks current authority and reserves atomically.
Already-admitted batch continuation does not consume another start. A refused
MCP batch or study call returns a tool error and retains its service status.
