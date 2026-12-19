# TradeAssembly Native Plugin Sandbox Support Matrix

`tradeassembly-sandbox` (`core-binaries/sandbox-launcher`) enforces plugin filesystem and egress isolation using OS-native kernel primitives paired with an in-process domain-allowlist HTTP/CONNECT proxy (`proxy.rs`). It does not require Node.js or `@anthropic-ai/sandbox-runtime`.

## Supported Operating Systems & Minimum Versions

| OS | Minimum Version | Filesystem Isolation | Network Isolation | Behavior Below Minimum |
|---|---|---|---|---|
| **macOS** | macOS 12+ (`darwin/arm64`, `darwin/x86_64`) | Seatbelt (`sandbox-exec -p`) | Seatbelt deny-all + proxy TCP port rule (`127.0.0.1:<port>`) | Fails closed on spawn failure |
| **Linux (offline / compute-only)** | **Linux 5.13+** (Landlock ABI >= 1) + `seccomp-bpf` (`x86_64` / `aarch64`) | Landlock LSM (`LANDLOCK_RULE_PATH_BENEATH`, unprivileged; works under Ubuntu 24.04 AppArmor `userns` restrictions) | `seccomp-bpf` rejects `AF_INET`, `AF_INET6`, `AF_PACKET` with `EPERM` | Fails closed loudly with required kernel version (`5.13`) |
| **Linux (outbound domain allowlist)** | **Linux 6.7+** (Landlock ABI >= 4) + `seccomp-bpf` (`x86_64` / `aarch64`) | Landlock LSM (longest-match override handling + deterministic nested-deny exclusion) | Landlock `LANDLOCK_RULE_NET_PORT` restricted strictly to `127.0.0.1:<proxy_port>` + `seccomp-bpf` blocks `AF_PACKET` and non-`SOCK_STREAM` UDP/raw egress | Fails closed loudly (`requires kernel >= 6.7`) rather than falling back to weaker isolation |
| **Windows** | **Windows 10 1809+ / Windows 11 / Server 2019+** | Per-invocation **AppContainer** SID + explicit DACLs (`allow_read` / `allow_write` / `deny_*`) + **Job Object** (`KILL_ON_JOB_CLOSE`) | No `INTERNET_CLIENT` capability (zero internet without proxy; `PrivateNetworkClientServer` only when routing through `AllowlistProxy`) | Fails closed loudly on `CreateAppContainerProfile` / ACL / `CreateProcessW` failure |

## Retirement Path for Bundled Node / `srt`

Consumer repositories (such as `TradeAssembly/components/Studio/packaging/sandbox/`) retain `@anthropic-ai/sandbox-runtime` only for pinned release bundles consumed before this Core release is tagged and pinned in `core-pin.json`. Once tagged and consumed downstream, bundled Node and `@anthropic-ai/sandbox-runtime` can be retired completely.
