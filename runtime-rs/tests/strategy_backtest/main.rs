pub use tradeassembly_runtime::{
    backtest_report, data_strategy, domain, historical_data, robustness_contracts,
    robustness_engine, strategy_kernel,
};
mod backtest_accounting;
mod backtest_contracts;
mod backtest_engine;
mod backtest_lifecycle;
mod backtest_owner_processing;
mod dataset_ingestion_surfaces;
mod demos;
#[path = "derivatives_analysis.rs"]
mod derivatives_analysis_tests;
mod reference_btc_roundtrip;
mod research_backtest_parity;
mod research_comparison_durable;
mod research_notebook_durable;
mod robustness_lifecycle;
#[path = "robustness_projection.rs"]
mod robustness_projection_tests;
mod robustness_service;
#[path = "strategy_kernel.rs"]
mod strategy_kernel_tests;
mod strategy_parity;
mod strategy_spec_v3;
