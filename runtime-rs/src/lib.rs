pub mod build_identity;
// Copyright (c) 2026 OptionLab LLC. All rights reserved.

pub mod adapters;
pub mod admin_control;
pub mod agent_launchd;
pub mod agent_runner;
pub mod agent_surfaces;
pub mod ai;
pub mod api_errors;
pub mod archive_outbox;
pub mod attribution_journal;
pub mod audit;
pub mod auth;
pub use tradeassembly_strategy::backtest_accounting;
pub mod backtest_contracts;
pub mod backtest_engine;
pub mod backtest_report;
#[cfg(feature = "hosted-identity")]
mod bitwarden_session;
mod broker_order_intent;
pub mod broker_submission;
pub mod builder_contract;
pub mod bus;
pub mod capability;
pub mod cli;
pub mod cli_identity;
pub mod conformance;
pub mod connection_profile;
pub mod control_plane;
#[path = "../../platform/control_plane_redaction.rs"]
mod control_plane_redaction;
pub mod data_pipeline;
pub mod data_strategy;
pub(crate) mod default_free_plugin_policy;
pub mod demos;
pub mod derivatives_analysis;
pub mod domain;
pub mod domain_store;
pub mod engine;
pub mod events;
pub mod execution_contracts;
pub mod execution_types;
pub mod exit;
pub mod finance_authority;
pub mod golden;
pub mod graphql;
pub mod historical_data;
pub mod http;
pub mod hub_identity;
pub mod identity_bootstrap;
pub mod instrument_master;
pub mod instrument_packs;
pub mod journal;
pub mod lifecycle_calendar;
pub(crate) mod live_execution_checks;
pub mod local_install;
pub mod local_live_authorization;
pub mod local_owner_identity;
pub mod option_selection;
pub mod selection_strategy;
#[doc(hidden)]
#[path = "../../platform/workspace_bootstrap.rs"]
pub mod workspace_bootstrap;

pub mod marketdata;
pub mod mcp;
pub mod messages;
pub use tradeassembly_simulation::monte_carlo;
pub mod onboarding;
pub mod openapi;
pub mod order_updates;
pub mod outbox;
pub mod platform_compute;
pub mod platform_events;
pub mod platform_storage;
pub(crate) mod plugin_catalog;
pub mod portfolio_reservations;
pub mod portfolio_risk;
pub mod ports;
pub mod report_envelope;
pub mod research_comparison;
pub mod research_notebook;
pub mod risk;
pub mod robustness_contracts;
pub use tradeassembly_simulation::robustness_engine;
pub mod robustness_projection;
pub mod runtime_config;
pub mod schedule_observation;
pub mod scheduler;
pub mod seed;
pub mod selector;
pub mod service;
pub mod session_schedule;
pub mod simbroker;
pub use tradeassembly_strategy::spec;
pub mod storage;
pub use tradeassembly_strategy::strategy_kernel;
pub mod strategy_lifecycle;
pub mod surfaces;
pub mod ta;
pub mod warden_launchd;
#[cfg(windows)]
#[path = "../../platform/windows_private.rs"]
pub mod windows_private;
pub mod worker_observation;
#[cfg(feature = "hosted-identity")]
pub mod workos_identity;
#[cfg(not(feature = "hosted-identity"))]
pub mod workos_identity {
    use crate::cli_identity::CliIdentity;
    use crate::runtime_config::RuntimeConfig;

    #[derive(Clone, Debug)]
    pub struct WorkosAuthManager {
        _config: RuntimeConfig,
    }

    impl WorkosAuthManager {
        pub fn new(config: RuntimeConfig) -> Self {
            Self { _config: config }
        }

        pub async fn login(&self) -> Result<CliIdentity, String> {
            Err("hosted_identity_feature_disabled".into())
        }

        pub async fn login_with_browser_opener<F>(&self, _open: F) -> Result<CliIdentity, String>
        where
            F: FnOnce(String) -> Result<(), String>,
        {
            Err("hosted_identity_feature_disabled".into())
        }

        pub async fn current_identity(&self) -> Result<CliIdentity, String> {
            Err("hosted_identity_feature_disabled".into())
        }

        pub fn logout(&self) -> Result<(), String> {
            Err("hosted_identity_feature_disabled".into())
        }

        pub async fn access_token_for_actor(&self, _actor: &str) -> Result<String, String> {
            Err("hosted_identity_feature_disabled".into())
        }

        pub async fn import_session(
            &self,
            _raw: &[u8],
            _subject_sha256: &str,
            _tenant_sha256: &str,
        ) -> Result<CliIdentity, String> {
            Err("hosted_identity_feature_disabled".into())
        }

        pub async fn migrate_to_bitwarden(&self) -> Result<(), String> {
            Err("hosted_identity_feature_disabled".into())
        }

        pub fn migrate_to_local_file(&self, _source: &str) -> Result<(), String> {
            Err("hosted_identity_feature_disabled".into())
        }
    }
}
