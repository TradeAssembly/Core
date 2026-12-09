//! Explicit full-fill OHLC limit model for owned research, not broker fills.
//! Orders become eligible only on a later observation in the same supplied
//! session. No calendar, intrabar path or queue priority is inferred here.
use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LimitObservation {
    pub bar: MarketObservation,
    pub high: PriceMicros,
    pub low: PriceMicros,
    pub event_end_ms: i64,
    /// Owning research must bind this to its immutable calendar evidence.
    pub session_id: String,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Proposal {
    pub quantity: Quantity,
    pub limit_price_micros: PriceMicros,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PolicyRefusal {
    PublishedRiskLimit,
    CloseFeeCashUnavailable,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProposalAdmission {
    Admit(Proposal),
    Refuse {
        proposal: Proposal,
        reason: PolicyRefusal,
    },
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    Pending,
    RejectedPolicy {
        reason: PolicyRefusal,
    },
    Filled {
        bar_index: usize,
        price_micros: PriceMicros,
        fee_micros: MoneyMicros,
    },
    RejectedLiquidity {
        bar_index: usize,
    },
    RejectedCapital {
        bar_index: usize,
    },
    SessionExpired,
    EndOfData,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderRecord {
    pub intent: OrderIntent,
    pub limit_price_micros: PriceMicros,
    pub session_id: String,
    pub outcome: Outcome,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResultRecord {
    pub kernel: KernelResult,
    /// Includes unfilled and expired orders, which never become a fill.
    pub orders: Vec<OrderRecord>,
}

/// Long-only, one-instrument cash research with explicit day sessions and full
/// fills. The callback runs at a completed bar, after actual prior simulated
/// fills. It receives no future bar and grants no execution authority.
/// Buy gaps improve to the open plus costs, capped at the limit; a later low
/// touching the limit fills at the limit. Sells use the symmetric rule.
/// Volume participation is checked at the fill bar. Partial/queue models are
/// deliberately refused rather than represented as this full-fill model.
pub fn run(
    observations: &[LimitObservation],
    signals: &[BooleanSignal],
    config: SimulationConfig,
    warmup: u64,
    mut propose: impl FnMut(
        &LimitObservation,
        OrderSide,
        Quantity,
        MoneyMicros,
    ) -> Result<Proposal, KernelError>,
) -> Result<ResultRecord, KernelError> {
    run_with_admission(
        observations,
        signals,
        config,
        warmup,
        |bar, side, position, cash| {
            propose(bar, side, position, cash).map(ProposalAdmission::Admit)
        },
    )
}

/// Host-admitted proposals retain ordinary policy refusals as outcomes. A
/// malformed proposal or failed calculation remains an error, never a refusal.
pub fn run_with_admission(
    observations: &[LimitObservation],
    signals: &[BooleanSignal],
    config: SimulationConfig,
    warmup: u64,
    mut propose: impl FnMut(
        &LimitObservation,
        OrderSide,
        Quantity,
        MoneyMicros,
    ) -> Result<ProposalAdmission, KernelError>,
) -> Result<ResultRecord, KernelError> {
    validate_simulation_config(config)?;
    if observations.is_empty()
        || observations.len() != signals.len()
        || warmup > 255
        || (warmup > 0 && warmup >= observations.len() as u64)
        || config.timing != ExecutionTiming::NextBarOpen
        || config.partial_fill_policy != PartialFillPolicy::Reject
    {
        return Err(KernelError::UnsupportedSemantics(
            "limit research requires explicit full-fill next-observation cash semantics",
        ));
    }
    let mut sessions = std::collections::BTreeSet::new();
    let mut previous_session = "";
    let mut previous_time = 0;
    for (index, observation) in observations.iter().enumerate() {
        let bar = &observation.bar;
        if bar.bar_index != index
            || bar.symbol.is_empty()
            || bar.symbol != observations[0].bar.symbol
            || observation.session_id.is_empty()
            || observation.session_id.len() > 256
            || observation.event_end_ms <= previous_time
            || bar.volume < 0
            || observation.low <= 0
            || observation.high < observation.low
            || !(observation.low..=observation.high).contains(&bar.open)
            || !(observation.low..=observation.high).contains(&bar.close)
        {
            return Err(KernelError::UnsupportedSemantics(
                "invalid limit research observation",
            ));
        }
        if observation.session_id != previous_session {
            if !sessions.insert(observation.session_id.as_str()) {
                return Err(KernelError::UnsupportedSemantics(
                    "limit research session reappeared",
                ));
            }
            previous_session = &observation.session_id;
        }
        previous_time = observation.event_end_ms;
    }
    let mut result = ResultRecord {
        kernel: KernelResult {
            decisions: vec![],
            orders: vec![],
            fills: vec![],
            rejects: vec![],
            ending_cash_micros: config.starting_cash_micros,
        },
        orders: vec![],
    };
    let mut position = 0;
    let mut pending: Option<usize> = None;
    for observation in observations {
        let bar = &observation.bar;
        if let Some(index) = pending {
            let order = &mut result.orders[index];
            if order.session_id != observation.session_id {
                order.outcome = Outcome::SessionExpired;
                pending = None;
            } else if let Some(price) = fill_price(observation, order, config)? {
                settle(&mut result.kernel, order, bar, price, config, &mut position)?;
                pending = None;
            }
        }
        let signal = signals[bar.bar_index];
        let side = if pending.is_some()
            || (bar.bar_index as u64) < warmup
            || signal.entry.is_none()
            || signal.exit.is_none()
        {
            None
        } else if position > 0 && signal.exit == Some(true) {
            Some(OrderSide::Sell)
        } else if position == 0 && signal.entry == Some(true) {
            Some(OrderSide::Buy)
        } else {
            None
        };
        let Some(side) = side else {
            result.kernel.decisions.push(Decision::NoSignal {
                bar_index: bar.bar_index,
            });
            continue;
        };
        let admission = propose(
            observation,
            side,
            position,
            result.kernel.ending_cash_micros,
        )?;
        let (proposal, refusal) = match admission {
            ProposalAdmission::Admit(proposal) => (proposal, None),
            ProposalAdmission::Refuse { proposal, reason } => (proposal, Some(reason)),
        };
        if proposal.quantity <= 0
            || proposal.limit_price_micros <= 0
            || (side == OrderSide::Sell && proposal.quantity != position)
        {
            return Err(KernelError::UnsupportedSemantics(
                "invalid limit research proposal",
            ));
        }
        let intent = OrderIntent {
            decision_bar_index: bar.bar_index,
            symbol: bar.symbol.clone(),
            side,
            quantity: proposal.quantity,
            notional_micros: None,
            timing: config.timing,
        };
        result
            .kernel
            .decisions
            .push(Decision::OrderIntent(intent.clone()));
        if refusal.is_none() {
            pending = Some(result.orders.len());
        }
        result.orders.push(OrderRecord {
            intent,
            limit_price_micros: proposal.limit_price_micros,
            session_id: observation.session_id.clone(),
            outcome: refusal.map_or(Outcome::Pending, |reason| Outcome::RejectedPolicy {
                reason,
            }),
        });
    }
    if let Some(index) = pending {
        result.orders[index].outcome = Outcome::EndOfData;
    }
    Ok(result)
}

fn fill_price(
    bar: &LimitObservation,
    order: &OrderRecord,
    config: SimulationConfig,
) -> Result<Option<PriceMicros>, KernelError> {
    let adverse = config
        .spread_bps
        .checked_add(config.slippage_bps)
        .ok_or(KernelError::ArithmeticOverflow)?;
    let limit = order.limit_price_micros;
    match order.intent.side {
        OrderSide::Buy if bar.bar.open <= limit => {
            Ok(Some(apply_bps_up(bar.bar.open, adverse)?.min(limit)))
        }
        OrderSide::Buy if bar.low <= limit => Ok(Some(limit)),
        OrderSide::Sell if bar.bar.open >= limit => {
            Ok(Some(apply_bps_down(bar.bar.open, adverse)?.max(limit)))
        }
        OrderSide::Sell if bar.high >= limit => Ok(Some(limit)),
        _ => Ok(None),
    }
}
fn settle(
    kernel: &mut KernelResult,
    record: &mut OrderRecord,
    bar: &MarketObservation,
    price: PriceMicros,
    config: SimulationConfig,
    position: &mut Quantity,
) -> Result<(), KernelError> {
    let order = SimulatedOrder {
        intent: record.intent.clone(),
        execution_bar_index: bar.bar_index,
    };
    kernel.orders.push(order.clone());
    let maximum = bar
        .volume
        .checked_mul(config.participation_bps)
        .ok_or(KernelError::ArithmeticOverflow)?
        / BPS_DENOMINATOR;
    let quantity = order.intent.quantity;
    if quantity > maximum {
        record.outcome = Outcome::RejectedLiquidity {
            bar_index: bar.bar_index,
        };
        kernel.rejects.push(Reject::Liquidity {
            decision_bar_index: order.intent.decision_bar_index,
        });
        return Ok(());
    }
    let gross = scaled_notional(quantity, price)?;
    let fee = calculate_fee_micros(quantity, gross, config)?;
    let cash = match order.intent.side {
        OrderSide::Buy => kernel
            .ending_cash_micros
            .checked_sub(gross)
            .and_then(|v| v.checked_sub(fee)),
        OrderSide::Sell => kernel
            .ending_cash_micros
            .checked_add(gross)
            .and_then(|v| v.checked_sub(fee)),
    }
    .ok_or(KernelError::ArithmeticOverflow)?;
    if cash < 0
        || (order.intent.side == OrderSide::Buy
            && (quantity > config.maximum_order_quantity_micros
                || gross > config.maximum_position_notional_micros))
    {
        record.outcome = Outcome::RejectedCapital {
            bar_index: bar.bar_index,
        };
        kernel.rejects.push(Reject::InsufficientCapital {
            decision_bar_index: order.intent.decision_bar_index,
        });
        return Ok(());
    }
    *position = match order.intent.side {
        OrderSide::Buy => position.checked_add(quantity),
        OrderSide::Sell => position.checked_sub(quantity),
    }
    .ok_or(KernelError::ArithmeticOverflow)?;
    kernel.ending_cash_micros = cash;
    record.outcome = Outcome::Filled {
        bar_index: bar.bar_index,
        price_micros: price,
        fee_micros: fee,
    };
    kernel.fills.push(Fill {
        order,
        quantity,
        price_micros: price,
        fee_micros: fee,
    });
    Ok(())
}

#[cfg(test)]
mod tests;
