use super::*;
fn config() -> SimulationConfig {
    SimulationConfig {
        timing: ExecutionTiming::NextBarOpen,
        fee_per_order_micros: 10_000,
        fee_per_unit_micros: 0,
        notional_fee_bps: 0,
        spread_bps: 10,
        slippage_bps: 20,
        participation_bps: 10_000,
        partial_fill_policy: PartialFillPolicy::Reject,
        starting_cash_micros: 1_000_000_000,
        maximum_order_quantity_micros: 10_000_000,
        maximum_position_notional_micros: 1_000_000_000,
    }
}
fn bars(values: &[(i64, i64, i64, &str)]) -> Vec<LimitObservation> {
    values
        .iter()
        .enumerate()
        .map(|(index, (open, low, high, session))| LimitObservation {
            bar: MarketObservation {
                bar_index: index,
                symbol: "SYNTHETIC".into(),
                open: open * 1_000_000,
                close: open * 1_000_000,
                volume: 100_000_000,
            },
            low: low * 1_000_000,
            high: high * 1_000_000,
            event_end_ms: (index as i64 + 1) * 60_000,
            session_id: (*session).into(),
        })
        .collect()
}
fn signals(count: usize, entries: &[usize], exits: &[usize]) -> Vec<BooleanSignal> {
    (0..count)
        .map(|i| BooleanSignal {
            entry: Some(entries.contains(&i)),
            exit: Some(exits.contains(&i)),
        })
        .collect()
}
fn buy() -> Proposal {
    Proposal {
        quantity: 1_000_000,
        limit_price_micros: 100_000_000,
    }
}

#[test]
fn pending_limit_does_not_fill_same_bar_or_expose_future_cash() {
    let input = bars(&[
        (100, 50, 100, "a"),
        (110, 108, 112, "a"),
        (105, 94, 108, "a"),
        (130, 120, 140, "a"),
    ]);
    let mut calls = vec![];
    let result = run(
        &input,
        &signals(4, &[0, 1], &[2]),
        config(),
        0,
        |bar, side, position, cash| {
            calls.push((bar.bar.bar_index, side, position, cash));
            Ok(Proposal {
                quantity: 1_000_000,
                limit_price_micros: if side == OrderSide::Buy {
                    100_000_000
                } else {
                    130_000_000
                },
            })
        },
    )
    .unwrap();
    assert_eq!(
        calls,
        vec![
            (0, OrderSide::Buy, 0, 1_000_000_000),
            (2, OrderSide::Sell, 1_000_000, 899_990_000)
        ]
    );
    assert_eq!(
        result
            .kernel
            .fills
            .iter()
            .map(|fill| fill.order.execution_bar_index)
            .collect::<Vec<_>>(),
        vec![2, 3]
    );
    assert_eq!(result.kernel.fills[0].price_micros, 100_000_000);
    assert_eq!(result.kernel.fills[1].price_micros, 130_000_000);
    assert_eq!(result.kernel.ending_cash_micros, 1_029_980_000);
    assert!(result
        .orders
        .iter()
        .all(|order| matches!(order.outcome, Outcome::Filled { .. })));
}

#[test]
fn favorable_open_improves_price_but_costs_cannot_cross_limit() {
    for (open, expected) in [(90, 90_270_000), (100, 100_000_000)] {
        let input = bars(&[(100, 100, 100, "a"), (open, open, open, "a")]);
        let result = run(&input, &signals(2, &[0], &[]), config(), 0, |_, _, _, _| {
            Ok(buy())
        })
        .unwrap();
        assert_eq!(result.kernel.fills[0].price_micros, expected);
    }
}

#[test]
fn unfilled_orders_expire_without_fabricating_fills_or_cash() {
    let input = bars(&[
        (110, 110, 110, "a"),
        (110, 110, 110, "a"),
        (90, 90, 90, "b"),
    ]);
    let result = run(&input, &signals(3, &[0], &[]), config(), 0, |_, _, _, _| {
        Ok(buy())
    })
    .unwrap();
    assert_eq!(result.orders[0].outcome, Outcome::SessionExpired);
    assert!(result.kernel.fills.is_empty());
    assert_eq!(
        result.kernel.ending_cash_micros,
        config().starting_cash_micros
    );
    let unfinished = run(
        &input[..2],
        &signals(2, &[0], &[]),
        config(),
        0,
        |_, _, _, _| Ok(buy()),
    )
    .unwrap();
    assert_eq!(unfinished.orders[0].outcome, Outcome::EndOfData);
    assert!(unfinished.kernel.fills.is_empty());
}

#[test]
fn limit_fills_still_enforce_capital_and_participation() {
    let input = bars(&[(100, 100, 100, "a"), (100, 100, 100, "a")]);
    let mut insufficient = config();
    insufficient.starting_cash_micros = 100_000_000;
    let result = run(
        &input,
        &signals(2, &[0], &[]),
        insufficient,
        0,
        |_, _, _, _| Ok(buy()),
    )
    .unwrap();
    assert_eq!(
        result.orders[0].outcome,
        Outcome::RejectedCapital { bar_index: 1 }
    );
    assert!(result.kernel.fills.is_empty());
    let mut thin = input.clone();
    thin[1].bar.volume = 999_999;
    let result = run(&thin, &signals(2, &[0], &[]), config(), 0, |_, _, _, _| {
        Ok(buy())
    })
    .unwrap();
    assert_eq!(
        result.orders[0].outcome,
        Outcome::RejectedLiquidity { bar_index: 1 }
    );
    assert!(result.kernel.fills.is_empty());
    assert_eq!(
        result.kernel.ending_cash_micros,
        config().starting_cash_micros
    );
}

#[test]
fn invalid_grid_and_unsupported_models_fail_before_calculation() {
    let input = bars(&[
        (100, 100, 100, "a"),
        (100, 100, 100, "b"),
        (100, 100, 100, "a"),
    ]);
    assert!(run(
        &input,
        &signals(3, &[0], &[]),
        config(),
        0,
        |_, _, _, _| panic!("invalid session grid")
    )
    .is_err());
    let mut malformed = input[..2].to_vec();
    malformed[1].high = 99_000_000;
    assert!(run(
        &malformed,
        &signals(2, &[0], &[]),
        config(),
        0,
        |_, _, _, _| panic!("invalid OHLC")
    )
    .is_err());
    let mut partial = config();
    partial.partial_fill_policy = PartialFillPolicy::Allow;
    assert!(run(
        &input[..2],
        &signals(2, &[0], &[]),
        partial,
        0,
        |_, _, _, _| panic!("unsupported partial model")
    )
    .is_err());
    let error = KernelError::UnsupportedSemantics("calculation failed");
    assert_eq!(
        run(
            &input[..2],
            &signals(2, &[0], &[]),
            config(),
            0,
            |_, _, _, _| Err(error.clone())
        ),
        Err(error)
    );
}

#[test]
fn warmup_and_missing_signals_do_not_call_policy_and_exits_remain_full_position() {
    let input = bars(&[
        (100, 100, 100, "a"),
        (100, 100, 100, "a"),
        (100, 100, 100, "a"),
    ]);
    let mut missing = signals(3, &[0, 1], &[]);
    missing[1].exit = None;
    assert!(run(&input, &missing, config(), 1, |_, _, _, _| panic!(
        "no eligible entry"
    ))
    .unwrap()
    .orders
    .is_empty());
    assert!(run(
        &input,
        &signals(3, &[0], &[1]),
        config(),
        0,
        |_, side, _, _| {
            Ok(if side == OrderSide::Buy {
                buy()
            } else {
                Proposal {
                    quantity: 500_000,
                    limit_price_micros: 100_000_000,
                }
            })
        }
    )
    .is_err());
}

#[test]
fn policy_refusal_records_an_outcome_without_filling_or_consuming_cash() {
    let input = bars(&[
        (100, 90, 110, "a"),
        (100, 90, 110, "a"),
        (100, 90, 110, "a"),
    ]);
    let mut calls = vec![];
    let result = run_with_admission(
        &input,
        &signals(3, &[0, 1], &[]),
        config(),
        0,
        |bar, _, position, cash| {
            calls.push((bar.bar.bar_index, position, cash));
            Ok(if bar.bar.bar_index == 0 {
                ProposalAdmission::Refuse {
                    proposal: buy(),
                    reason: PolicyRefusal::PublishedRiskLimit,
                }
            } else {
                ProposalAdmission::Admit(buy())
            })
        },
    )
    .unwrap();
    assert_eq!(calls, vec![(0, 0, 1_000_000_000), (1, 0, 1_000_000_000)]);
    assert_eq!(result.orders.len(), 2);
    assert_eq!(
        result.orders[0].outcome,
        Outcome::RejectedPolicy {
            reason: PolicyRefusal::PublishedRiskLimit
        }
    );
    assert!(matches!(
        result.orders[1].outcome,
        Outcome::Filled { bar_index: 2, .. }
    ));
    assert_eq!(result.kernel.fills.len(), 1);
    assert_eq!(result.kernel.ending_cash_micros, 899_990_000);
    assert_eq!(result.kernel.orders.len(), 1);
    let invalid = run_with_admission(&input, &signals(3, &[0], &[]), config(), 0, |_, _, _, _| {
        Ok(ProposalAdmission::Refuse {
            proposal: Proposal {
                quantity: 0,
                ..buy()
            },
            reason: PolicyRefusal::PublishedRiskLimit,
        })
    });
    assert!(
        invalid.is_err(),
        "malformed calculation must not hide behind a refusal"
    );
}
