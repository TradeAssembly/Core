# Local domain action completion receipts

Dataset ingestion responses include an optional `completionReceipt` when the
ingestion is durably completed and its bound immutable snapshot is present and
passes integrity verification. Requested, validating, blocked, failed, canceled,
missing or mismatched outcomes do not yield a completion receipt.

The additive receipt schema is `tradeassembly.domain_action_completion.v1`:
`action` is `dataset_import_committed`, `outcomeReference` is an opaque,
domain-separated reference, and `occurredAtMs` is the persisted completion time.
Retrying or reading the same outcome after restart preserves that reference and
time. The receipt contains no actor, strategy, dataset name/path, credentials or
financial data. Existing owner authorization still controls access to ingestion
responses.

This is a neutral local domain surface, not telemetry collection, consent,
attribution, or export authorization. There is no network sink, hosted account
requirement, private dependency, or new telemetry opt-in. Existing local telemetry
choice is unchanged. Consumers must separately validate current consent and their
own approved schema before any telemetry projection. A request, UI click, health
check or arbitrary receipt-shaped input does not establish a completed action.

This source change has focused dataset-ingestion tests and library lint evidence;
it has not been published, integrated into a consumer pin or release-qualified.
