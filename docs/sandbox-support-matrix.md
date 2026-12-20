# Sandbox Support Matrix

TradeAssembly uses a thin, zero-Node native Rust sandbox launcher (`tradeassembly-sandbox` / `tradeassembly-sandbox-launcher`) on macOS and Linux, and preserves the bundled launcher path on Windows until a dedicated Windows-CI WFP AppContainer or WASI follow-up lands. All supported hosts fail closed when required isolation primitives are absent.

## Operating Systems & Minimum Versions

| OS | Mechanism | Minimum Requirement | Network Allowlist Strategy | Fail-Closed Behavior |
| :--- | :--- | :--- | :--- | :--- |
| **macOS** | Seatbelt (`sandbox-exec` SBPL) | macOS (any supported Apple Silicon / x86_64 release) | Host `AllowlistProxy` on `127.0.0.1:<port>` + `(remote tcp "localhost:<port>")`; non-loopback & all other traffic denied | Exits non-zero if `sandbox-exec` or settings fail validation |
| **Linux (`x86_64`, `aarch64`)** | Landlock LSM + `seccomp-bpf` + unprivileged netns relay | **Kernel >= 5.13** (Landlock ABI >= 1) + `CONFIG_SECCOMP_FILTER` | **Offline (`allowedDomains == []`):** `seccomp` allowlists `AF_UNIX` only (blocks `x32`, `io_uring`, `AF_INET`/`AF_INET6`/`AF_PACKET`) + Landlock ABI >= 4 TCP denial when available.<br>**Proxied:** Child runs inside unprivileged `CLONE_NEWUSER \| CLONE_NEWNET` with only `lo` configured and a `127.0.0.1:<port>` ↔ host UDS relay to `AllowlistProxy`; `seccomp` allows `AF_UNIX` and IP `SOCK_STREAM` TCP only (child has no route off `lo`) | Returns an explicit error if Landlock ABI < 1, arch != `x86_64`/`aarch64`, nested `deny_write` under `allow_write` is requested, or `CLONE_NEWUSER \| CLONE_NEWNET` is blocked (e.g., Ubuntu 24.04 AppArmor without userns profile) |
| **Windows** | Bundled launcher path | Supported Windows release | Retains existing bundled launcher (`PACKAGE` runtime) | Exits non-zero if bundled runtime is unavailable (no silent host execution). Native AppContainer tracked separately |

## Linux Landlock Filesystem Rules

1. **Canonicalization & Tie-Breaking:** Existing allowed and denied paths (and nearest existing ancestors for non-existent denied paths) are resolved before rule generation so symlinks and `..` segments cannot bypass `deny_read` or `deny_write`. On equal path depth ties, deny wins.
2. **Allowlist-Only Semantics:**
   - **Nested `deny_read` under `allow_read`:** Supported when every nested denied target already exists by partitioning non-excluded sibling entries (including rejecting symlinks whose target points to a denied path). Missing nested targets fail closed.
   - **Nested `deny_write` under `allow_write`:** Landlock has no negative path rule, and sibling partitioning prevents creating new files in the parent directory; nested `deny_write` inside `allow_write` fails closed with an explicit error.
3. **`/proc/self` Isolation:** Opened inside `pre_exec` (post-`fork()`) before `landlock_restrict_self` so the child sees its own `/proc/self` without exposing the parent launcher's `/proc/<parent_pid>`.
4. **Defense-in-Depth (`ABI >= 6`):** Enables `LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET` when supported by the running kernel.
