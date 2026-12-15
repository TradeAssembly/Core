// Copyright (c) 2026 OptionLab LLC. All rights reserved.

#[path = "../roles/mod.rs"]
mod roles;

use clap::Parser;
use std::ffi::OsString;
use std::path::Path;
use std::process;
use tradeassembly_runtime::cli::{
    run_with_service, runtime_config_from_cli, service_from_cli, Cli,
};

fn basename_without_exe(arg0: &OsString) -> String {
    let name = Path::new(arg0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("tradeassembly");
    name.strip_suffix(".exe").unwrap_or(name).to_string()
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    let invoked = args.first().map(basename_without_exe).unwrap_or_default();
    match invoked.as_str() {
        "tradeassembly-core-runner" => {
            roles::core_runner::main_entry(args);
            return;
        }
        "tradeassembly-connected-runner" => {
            roles::connected_runner::main_entry(args);
            return;
        }
        "tradeassembly-reach-node" => {
            roles::reach_node::main_entry(args);
            return;
        }
        _ => {}
    }

    if args.get(1).and_then(|s| s.to_str()) == Some("__role") {
        if let Some(role) = args.get(2).and_then(|s| s.to_str()).map(str::to_owned) {
            let mut forwarded = Vec::with_capacity(args.len().saturating_sub(2));
            let exe_name = match role.as_str() {
                "core-runner" => "tradeassembly-core-runner",
                "connected-runner" => "tradeassembly-connected-runner",
                "reach-node" => "tradeassembly-reach-node",
                other => {
                    eprintln!("unknown tradeassembly role: {other}");
                    process::exit(2);
                }
            };
            forwarded.push(OsString::from(exe_name));
            forwarded.extend(args.into_iter().skip(3));
            match role.as_str() {
                "core-runner" => roles::core_runner::main_entry(forwarded),
                "connected-runner" => roles::connected_runner::main_entry(forwarded),
                "reach-node" => roles::reach_node::main_entry(forwarded),
                _ => unreachable!(),
            }
            return;
        }
    }

    tradeassembly_runtime::build_identity::install(env!("TRADEASSEMBLY_CORE_REVISION"))
        .expect("compiled Core build identity");
    let cli = Cli::parse_from(args);
    if let Some(code) = tradeassembly_runtime::cli::run_installation_command(&cli) {
        process::exit(code);
    }
    let config = match runtime_config_from_cli(&cli) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("runtime configuration failed: {error}");
            process::exit(2);
        }
    };
    let service = match service_from_cli(&cli) {
        Ok(service) => service,
        Err(error) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("TradeAssembly async runtime initialization failed");
            if let Some(code) = runtime
                .block_on(async { tradeassembly_runtime::cli::run_setup_only_mcp(&cli, &config) })
            {
                process::exit(code);
            }
            eprintln!("runtime initialization failed: {error}");
            process::exit(2);
        }
    };
    let exit_code = {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("TradeAssembly async runtime initialization failed");
        runtime.block_on(run_with_service(cli, &service, &config))
    };
    process::exit(exit_code);
}
