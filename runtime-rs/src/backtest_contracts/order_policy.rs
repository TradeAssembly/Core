//! Declared research assumptions for the published Paper order policy. These
//! inputs are modeled facts, never broker observations or execution authority.
use serde::{Deserialize, Serialize};
use tradeassembly_plugin_sdk::{
    execution::{Decimal, PositionAction, Rounding},
    execution_calculation::{CalculationInput, InputVersion},
    execution_snapshot::*,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum ModelVersion {
    #[serde(rename = "tradeassembly.research-order-policy-model.v1")]
    V1,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountModel {
    IsolatedLongOnlyCash,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuoteModel {
    CompletedBarCloseWithDeclaredHalfSpread,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FillModel {
    FullLimitNextObservationWithinDaySession,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResearchOrderPolicyModel {
    pub schema_version: ModelVersion,
    pub policy_sha256: String,
    /// Hash of the complete host-resolved PinnedOperation, not a caller label.
    pub calculation_sha256: String,
    /// Hash of the exact published managed-exit policy, if present.
    pub exit_policy_sha256: Option<String>,
    #[schemars(with = "serde_json::Value")]
    pub metadata: InstrumentMetadata,
    pub account_model: AccountModel,
    pub quote_model: QuoteModel,
    pub half_spread_micros: i64,
    pub fill_model: FillModel,
    pub acknowledge_research_assumptions: bool,
}

impl ResearchOrderPolicyModel {
    pub fn validate(&self) -> Result<(), String> {
        if !super::digest(&self.policy_sha256)
            || !super::digest(&self.calculation_sha256)
            || self
                .exit_policy_sha256
                .as_deref()
                .is_some_and(|v| !super::digest(v))
            || !self.acknowledge_research_assumptions
            || !(0..=tradeassembly_plugin_sdk::canonical::MAX_EXACT_INTEGER as i64)
                .contains(&self.half_spread_micros)
        {
            return Err("typed_backtest_order_policy_model_invalid".into());
        }
        self.metadata.validate()?;
        let m = &self.metadata;
        if !*m.tradable.required()?
            || !*m.standard_deliverable.required()?
            || m.expires_at_ms.required()?.is_some()
            || *m.multiplier.required()? != "1".parse::<Decimal>()?
            || m.quote_currency.required()?.decimals > 6
        {
            return Err("typed_backtest_order_policy_metadata_unsupported".into());
        }
        m.quantity_unit.required()?;
        for value in [
            m.minimum_quantity.required()?,
            m.quantity_increment.required()?,
            m.price_increment.required()?,
        ] {
            value.multiply("1".parse()?)?.round(6, Rounding::Exact)?;
        }
        Ok(())
    }

    /// Only completed-bar inputs and the simulator's current ledger are used.
    /// The explicit model envelope must be retained alongside this SDK payload.
    /// SDK Paper mode is a modeled account shape, not a provider account grant.
    pub fn calculation_input(
        &self,
        event_end_ms: i64,
        as_of_ms: i64,
        close_micros: i64,
        cash_micros: i64,
        position_micros: i64,
        parameters: serde_json::Value,
    ) -> Result<CalculationInput, String> {
        self.validate()?;
        if close_micros <= self.half_spread_micros
            || cash_micros < 0
            || position_micros < 0
            || self.metadata.time.known_at_ms > as_of_ms
        {
            return Err("typed_backtest_modeled_ledger_invalid".into());
        }
        let time = ObservationTime {
            observed_at_ms: event_end_ms,
            known_at_ms: as_of_ms,
            basis: TimeBasis::HostAcquired,
        };
        time.validate()?;
        let cash = decimal_micros(cash_micros)?;
        let quantity = decimal_micros(position_micros)?;
        let gross = quantity
            .multiply(decimal_micros(close_micros)?)?
            .round(12, Rounding::Exact)?;
        let m = &self.metadata;
        let currency = m.quote_currency.required()?.clone();
        let account = AccountSnapshot {
            schema_version: AccountVersion::V1,
            account_ref: "research-modeled-cash".into(),
            provider_account_id: "research-model-no-provider-account".into(),
            mode: TradingMode::Paper,
            currency: currency.clone(),
            time: time.clone(),
            coverage: Coverage {
                account_complete: true,
                positions_complete: true,
                open_orders_complete: true,
            },
            cash_balance: observed(cash),
            non_marginable_buying_power: observed(cash),
            borrowing_debt: observed(Decimal::ZERO),
            gross_exposure: observed(gross),
            instrument_permissions: vec![InstrumentPermission {
                asset_class: m.asset_class.clone(),
                instrument_family: m.instrument_family.clone(),
                actions: observed(vec![PositionAction::BuyToOpen, PositionAction::SellToClose]),
            }],
            positions: observed(if position_micros == 0 {
                vec![]
            } else {
                vec![Position {
                    instrument_id: m.instrument_id.clone(),
                    side: HoldingSide::Long,
                    quantity,
                    gross_value: observed(gross),
                }]
            }),
            // The limit kernel calls the calculator only without a pending order.
            open_orders: observed(vec![]),
        };
        let quote = Quote {
            schema_version: QuoteVersion::V1,
            instrument_id: m.instrument_id.clone(),
            currency,
            time,
            origin: QuoteOrigin::ExplicitModel,
            source_profile: "research-completed-close-spread.v1".into(),
            indicative: observed(true),
            bid: observed(decimal_micros(close_micros - self.half_spread_micros)?),
            ask: observed(decimal_micros(
                close_micros
                    .checked_add(self.half_spread_micros)
                    .ok_or("typed_backtest_modeled_quote_overflow")?,
            )?),
        };
        account.validate()?;
        quote.validate()?;
        tradeassembly_plugin_sdk::data_package::metadata_budget(&parameters)?;
        if !parameters.is_object() {
            return Err("typed_backtest_modeled_parameters_invalid".into());
        }
        Ok(CalculationInput {
            schema_version: InputVersion::V1,
            account,
            metadata: m.clone(),
            quote,
            available_cash: cash,
            parameters,
        })
    }
}
fn observed<T>(value: T) -> Observed<T> {
    Observed::Available { value }
}
fn decimal_micros(value: i64) -> Result<Decimal, String> {
    value
        .to_string()
        .parse::<Decimal>()?
        .checked_divide("1000000".parse()?, 6, Rounding::Exact)
}
