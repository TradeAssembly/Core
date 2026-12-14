# Core engineering

Keep the engine local-first, independently usable and free of hosted implementations, embedded credentials and trading advice. Users control strategy, risk and activation. No live activation, broker orders or publication without explicit authorization. Preserve public interfaces, exact source identity and consumer pins.

Protect decimal accounting, order transitions, deterministic evaluation, scheduling, journal/replay, recovery and policy enforcement. Test duplicate, late and interrupted delivery. Reconcile uncertain outcomes before retrying. Keep authority and idempotency bound to every effect. Use isolated fixtures with explicit ownership. Never disable ownership checks for tests.

Choose the implementation and sequence from the requested outcome. Historical extraction plans, machine paths and old task authorizations do not govern new work. Use a non-main branch and preserve concurrent work. Keep unpublished development in the private coordinator source-pack channel. Public Core release requires separate approval.

Local agent harness: Select an operating mode before acting: planning is read-only and implementation requires a change request. Historical references to .codex/README.md, .codex/agents/, .codex/workflows/ and .codex/skills/ describe optional tooling where present. Do not reconstruct missing agent scaffolding. Codex subprocess review is manual-only and requires an explicit human request.

Use focused checks for changed behavior. Preserve language, source, security and dependency checks, nextest coverage, doctests and contracts. Use the full clean-source `just verify` gate at integration. Development verification cannot qualify a release.

## Distribution

Follow docs/distribution.md and current executable distribution contracts. Preserve frozen bytes, target-specific evidence, package integrity, sandboxing, installed upgrade and rollback tests and workspaceRecovery proof. Never reseal a workspace to pass import. Do not confuse experimental builds, inventory or registry reads with native qualification. No install scripts, build-on-install, unsandboxed fallback, active-rig upgrades or automatic strategy activation.

## Local credential custody

Local Core defaults to protected application-state files under the selected
installation state directory. Bitwarden and OS keyrings are optional explicit
adapters only; no developer, test, CI, or operator path may require them.
Private directories are mode 0700 and secret files mode 0600. Reject symlinks,
malformed records, unsafe permissions, identity mismatches, and ambiguous
replacement. Use exclusive creation, atomic replacement, and process locks.
Never regenerate an established installation identity or copy Core sessions into
Relay. Explicit migration verifies current identity and readback, preserves the
legacy entry, and retains refresh and authority bindings.
Do not invent encryption with a neighboring key file. This policy applies to
customer installation/execution, development, tests, CI and local deployment
tooling, and supersedes older mandatory local Bitwarden or keyring guidance.
Existing server-side secret stores remain unchanged.
