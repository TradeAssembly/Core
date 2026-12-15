//! Reference deterministic BTC/USD round-trip and accounting verification.
//!
//! Covers the Plan.md canonical reference scenario:
//!   observe 100 -> enter at 101 -> decide exit at 104 -> fill at 103
//!   => 2 fills, flat position, exact gain +2 quote units (+2_000_000 micros).
//!   Perturbation: exit fill at 102 => exact gain +1 quote unit (+1_000_000 micros).

use serde_json::json;
use std::collections::BTreeMap;
use tradeassembly_strategy::backtest_accounting::{
    account, AccountingFill, AccountingInput, EndOfDataPolicy,
};
use tradeassembly_strategy::spec::btc_exit_demo_spec_payload;
use tradeassembly_strategy::strategy_kernel::{
    run, run_with_signals_after_warmup, BooleanSignal, CompiledStrategy, ExecutionTiming,
    KernelError, KernelMode, MarketObservation, OrderSide, PartialFillPolicy, Reject,
    SimulationConfig,
};

const UNIT: i64 = 1_000_000;

fn btc_spec(entry: &str, exit: &str, qty: i64) -> serde_json::Value {
    let mut spec = btc_exit_demo_spec_payload();
    spec["stages"]["evaluate"]["substeps"][0]["config"] = json!({
        "tradeassembly.expression": entry,
        "tradeassembly.quantity": qty,
    });
    spec["stages"]["exit_policy"]["substeps"][0]["config"]["tradeassembly.expression"] =
        json!(exit);
    spec
}

fn zero_fee_config(timing: ExecutionTiming, starting_cash_micros: i64) -> SimulationConfig {
    SimulationConfig {
        timing,
        fee_per_order_micros: 0,
        fee_per_unit_micros: 0,
        notional_fee_bps: 0,
        spread_bps: 0,
        slippage_bps: 0,
        participation_bps: 10_000,
        partial_fill_policy: PartialFillPolicy::Reject,
        starting_cash_micros,
        maximum_order_quantity_micros: 10 * UNIT,
        maximum_position_notional_micros: starting_cash_micros,
    }
}

fn btc_obs(bar_index: usize, open: i64, close: i64, volume: i64) -> MarketObservation {
    MarketObservation {
        bar_index,
        symbol: "BTC/USD".to_string(),
        open,
        close,
        volume,
    }
}

#[test]
fn reference_btc_usd_next_bar_open_roundtrip_gain_2_and_perturbation_1() {
    let compiled = CompiledStrategy::compile_json(&btc_spec(
        "bar.close == 100000000",
        "bar.close >= 104000000",
        UNIT,
    ))
    .expect("compile reference BTC strategy");
    let starting_cash = 1_000 * UNIT;

    // Canonical sequence:
    // Bar 0: observe close=100 -> Buy signal -> fills at Bar 1 open=101
    // Bar 1: open=101, close=102 -> hold
    // Bar 2: open=102, close=104 -> Exit signal -> fills at Bar 3 open=103
    // Bar 3: open=103, close=103 -> flat
    let obs_gain_2 = vec![
        btc_obs(0, 100 * UNIT, 100 * UNIT, 10 * UNIT),
        btc_obs(1, 101 * UNIT, 102 * UNIT, 10 * UNIT),
        btc_obs(2, 102 * UNIT, 104 * UNIT, 10 * UNIT),
        btc_obs(3, 103 * UNIT, 103 * UNIT, 10 * UNIT),
    ];
    let sim = run(
        KernelMode::Backtest,
        &compiled,
        &obs_gain_2,
        zero_fee_config(ExecutionTiming::NextBarOpen, starting_cash),
    )
    .expect("run gain-2 simulation");

    assert_eq!(sim.fills.len(), 2);
    assert_eq!(sim.fills[0].order.intent.side, OrderSide::Buy);
    assert_eq!(sim.fills[0].price_micros, 101 * UNIT);
    assert_eq!(sim.fills[0].order.execution_bar_index, 1);
    assert_eq!(sim.fills[1].order.intent.side, OrderSide::Sell);
    assert_eq!(sim.fills[1].price_micros, 103 * UNIT);
    assert_eq!(sim.fills[1].order.execution_bar_index, 3);
    assert_eq!(sim.ending_cash_micros, starting_cash + 2 * UNIT);

    let acct = account(&AccountingInput {
        starting_cash_micros: starting_cash,
        fills: sim
            .fills
            .iter()
            .map(AccountingFill::from_kernel_fill)
            .collect(),
        cash_entries: vec![],
        marks_micros: BTreeMap::from([("BTC/USD".to_string(), 103 * UNIT)]),
        end_of_data: EndOfDataPolicy::MarkToMarket,
        reconciliation_tolerance_micros: 0,
    })
    .expect("exact zero-tolerance accounting");
    assert_eq!(acct.realized_pnl_micros, 2 * UNIT);
    assert_eq!(acct.unrealized_pnl_micros, 0);
    assert_eq!(acct.ending_cash_micros, starting_cash + 2 * UNIT);
    assert_eq!(acct.ending_equity_micros, starting_cash + 2 * UNIT);
    assert!(acct.positions.is_empty());
    assert_eq!(acct.reconciliation_residual_micros, 0);

    // Perturbation: change exit fill open from 103 to 102 -> gain becomes +1 quote unit.
    let mut obs_gain_1 = obs_gain_2;
    obs_gain_1[3] = btc_obs(3, 102 * UNIT, 102 * UNIT, 10 * UNIT);
    let sim_1 = run(
        KernelMode::Backtest,
        &compiled,
        &obs_gain_1,
        zero_fee_config(ExecutionTiming::NextBarOpen, starting_cash),
    )
    .expect("run gain-1 perturbation");
    assert_eq!(sim_1.fills.len(), 2);
    assert_eq!(sim_1.fills[1].price_micros, 102 * UNIT);
    assert_eq!(sim_1.ending_cash_micros, starting_cash + UNIT);

    let acct_1 = account(&AccountingInput {
        starting_cash_micros: starting_cash,
        fills: sim_1
            .fills
            .iter()
            .map(AccountingFill::from_kernel_fill)
            .collect(),
        cash_entries: vec![],
        marks_micros: BTreeMap::from([("BTC/USD".to_string(), 102 * UNIT)]),
        end_of_data: EndOfDataPolicy::MarkToMarket,
        reconciliation_tolerance_micros: 0,
    })
    .expect("exact zero-tolerance accounting for perturbation");
    assert_eq!(acct_1.realized_pnl_micros, UNIT);
    assert_eq!(acct_1.ending_cash_micros, starting_cash + UNIT);
    assert_eq!(acct_1.reconciliation_residual_micros, 0);
}

#[test]
fn warmup_blocks_early_trades_and_same_bar_open_forbids_close_lookahead() {
    // 1. SameBarOpen must reject an expression reading bar.close (anti-lookahead).
    let lookahead = CompiledStrategy::compile_json(&btc_spec(
        "bar.close >= 100000000",
        "bar.close >= 104000000",
        UNIT,
    ))
    .expect("compile strategy");
    let obs = vec![
        btc_obs(0, 100 * UNIT, 100 * UNIT, 10 * UNIT),
        btc_obs(1, 101 * UNIT, 104 * UNIT, 10 * UNIT),
        btc_obs(2, 103 * UNIT, 103 * UNIT, 10 * UNIT),
    ];
    let err = run(
        KernelMode::Backtest,
        &lookahead,
        &obs,
        zero_fee_config(ExecutionTiming::SameBarOpen, 1_000 * UNIT),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            KernelError::UnsupportedSemantics("same-bar open requires a bar.open signal")
        ),
        "expected lookahead guard error, got: {err:?}"
    );

    // 2. Warmup gate suppresses entries during warmup observations (indices 0, 1).
    let signals = vec![
        BooleanSignal {
            entry: Some(true),
            exit: Some(false),
        },
        BooleanSignal {
            entry: Some(true),
            exit: Some(false),
        },
        BooleanSignal {
            entry: Some(false),
            exit: Some(false),
        },
    ];
    let warmup_sim = run_with_signals_after_warmup(
        &obs,
        &signals,
        UNIT,
        zero_fee_config(ExecutionTiming::NextBarOpen, 1_000 * UNIT),
        2,
    )
    .expect("warmup simulation");
    assert!(
        warmup_sim.fills.is_empty(),
        "warmup bars must emit zero fills"
    );

    // 3. Partial fill policies: Reject drops the fill with Liquidity; Allow caps to available volume.
    let single_entry = CompiledStrategy::compile_json(&btc_spec(
        "bar.close == 100000000",
        "bar.close >= 104000000",
        UNIT,
    ))
    .expect("compile single-entry strategy");
    let thin_obs = vec![
        btc_obs(0, 100 * UNIT, 100 * UNIT, 10 * UNIT),
        btc_obs(1, 101 * UNIT, 102 * UNIT, UNIT / 2), // max fillable = 0.5 BTC
    ];
    let mut reject_cfg = zero_fee_config(ExecutionTiming::NextBarOpen, 1_000 * UNIT);
    reject_cfg.partial_fill_policy = PartialFillPolicy::Reject;
    let rejected = run(KernelMode::Backtest, &single_entry, &thin_obs, reject_cfg).unwrap();
    assert!(rejected.fills.is_empty());
    assert_eq!(rejected.rejects.len(), 1);
    assert!(matches!(rejected.rejects[0], Reject::Liquidity { .. }));

    let mut allow_cfg = zero_fee_config(ExecutionTiming::NextBarOpen, 1_000 * UNIT);
    allow_cfg.partial_fill_policy = PartialFillPolicy::Allow;
    let allowed = run(KernelMode::Backtest, &single_entry, &thin_obs, allow_cfg).unwrap();
    assert_eq!(allowed.fills.len(), 1);
    assert_eq!(allowed.fills[0].quantity, UNIT / 2);
}
