# Copyright (c) 2026 OptionLab LLC. All rights reserved.
default:
    @just --list

verify:
    cargo xtask verify

setup:
    cargo xtask setup

check:
    cargo xtask check

build:
    cargo xtask build

# Owning wire and durable-journal contracts; no hosted dependency.
contract-test:
    cargo test --locked -p tradeassembly-core-binaries --test runners_protocol runner_compatibility
    cargo test --locked -p tradeassembly-runtime --test surfaces_parity journal_read_contract
    cargo test --locked -p tradeassembly-runtime --test auth_policy_security public_workspace
    cargo test --locked -p tradeassembly-runtime --test strategy_backtest backtest_engine::public_workspace_roundtrip
    cargo test --locked -p tradeassembly-runtime --lib authentication_method_is_
    just portable-workspace-test

portable-workspace-test:
    cargo test --locked -p tradeassembly-runtime --lib local_workspace_cli_remains_account_free_and_rejects_server_profiles

# Targeted iteration. Cargo selects dependencies; no clean, provider, or install.
build-target package binary:
    cargo build --locked --package '{{package}}' --bin '{{binary}}'

test-package package:
    cargo test --locked --package '{{package}}'

# Exact development artifacts consumed by the coordinator's local manifest.
build-artifacts:
    cargo build --locked --package tradeassembly-core-binaries --bin tradeassembly
    cargo build --locked --package tradeassembly-sandbox-launcher --bin tradeassembly-sandbox
    ln -sf tradeassembly target/debug/tradeassembly-core-runner
    ln -sf tradeassembly target/debug/tradeassembly-connected-runner
    ln -sf tradeassembly target/debug/tradeassembly-reach-node
