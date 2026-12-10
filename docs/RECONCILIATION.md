# Paper-only Reach integration — 2026-10-23

Isolated codex/core-paper-only-20261023 from a16d4a769258fb7354d9102017533850020f8f2c.
No remote action, producer pin change or release claim. Other Core worktrees remain untouched.

V2 requires the paper_only constraint in canonical command digest and signed node acceptance.
The accepted response must preserve that digest. Local transitions compare-and-swap the
exact durable deployment after mode/version checks. Deployment writers also use atomic
expectations and cannot change mode while active. Legacy v1 wire/digests remain unchanged;
existing local policy still governs every activation. Core has no beta/price/credential policy.

Qualification evidence is collected by the isolated coordinator against exact Hub/Relay
candidates. Production artifact, platform, release-lock and rollout approval remain deferred.
