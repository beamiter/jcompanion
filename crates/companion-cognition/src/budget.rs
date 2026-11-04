//! Money budget by reservation (design section 16).
//!
//! Before dispatch, reserve an upper bound: request bytes as input tokens (a
//! token is at least one byte) plus the whole output allowance, which also
//! covers billed reasoning. After the response, settle on provider-reported
//! usage. A request that was dispatched but returned no usage (timeout,
//! transport loss, crash) keeps its full reservation as spent: it may have been
//! billed. Only a request that provably never left is released.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Standard short-context text prices as read on 2026-11-03 (USD per 1M tokens).
pub const PRICE_VERSION: &str = "openai-standard-text-2026-11-03";
pub const MAX_RESERVATIONS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input_micro_usd_per_mtok: u64,
    pub output_micro_usd_per_mtok: u64,
}

pub fn table_price(model: &str) -> Option<Price> {
    let (i, o) = match model {
        "gpt-6-luna" => (100_000, 500_000),
        "gpt-6.1-sol" => (2_000_000, 10_000_000),
        "gpt-6-astra" => (10_000_000, 50_000_000),
        _ => return None,
    };
    Some(Price {
        input_micro_usd_per_mtok: i,
        output_micro_usd_per_mtok: o,
    })
}

fn cost(tokens: u64, micro_usd_per_mtok: u64) -> u64 {
    let n = u128::from(tokens) * u128::from(micro_usd_per_mtok);
    n.div_ceil(1_000_000).min(u128::from(u64::MAX)) as u64
}

impl Price {
    pub fn cost(&self, input_tokens: u64, output_tokens: u64) -> u64 {
        cost(input_tokens, self.input_micro_usd_per_mtok)
            .saturating_add(cost(output_tokens, self.output_micro_usd_per_mtok))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    /// The user explicitly asked.
    User,
    /// Event-driven or reflective cognition nobody asked for this second.
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub daily_micro_usd: u64,
    pub background_micro_usd: u64,
    /// Background requests stop once committed spend reaches this share of the day.
    pub background_stop_percent: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            daily_micro_usd: 2_000_000,
            background_micro_usd: 100_000,
            background_stop_percent: 80,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Normal,
    BackgroundPaused,
    Exhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetError {
    Exhausted,
    BackgroundPaused,
    Duplicate,
    TooManyInflight,
}
impl BudgetError {
    pub fn as_str(self) -> &'static str {
        match self {
            BudgetError::Exhausted => "budget_exhausted",
            BudgetError::BackgroundPaused => "background_budget_paused",
            BudgetError::Duplicate => "budget_duplicate_reservation",
            BudgetError::TooManyInflight => "budget_too_many_inflight",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reservation {
    pub lane: Lane,
    pub micro_usd: u64,
    pub model: String,
    pub price: Price,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    pub schema: u32,
    pub price_version: String,
    /// Local day number the totals belong to (caller-defined, e.g. unix day).
    pub day: u64,
    pub spent_micro_usd: u64,
    pub background_spent_micro_usd: u64,
    /// Settlements where the provider reported no usage; charged in full.
    pub unknown_billing: u32,
    pub reserved: BTreeMap<String, Reservation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    Usage(u64),
    /// No provider usage: the full reservation stays spent.
    Unknown(u64),
}

impl Ledger {
    pub fn new(day: u64) -> Self {
        Self {
            schema: 1,
            price_version: PRICE_VERSION.into(),
            day,
            ..Self::default()
        }
    }

    /// Outstanding reservations always count against today: they may still bill.
    fn roll(&mut self, day: u64) {
        if day > self.day {
            self.day = day;
            self.spent_micro_usd = 0;
            self.background_spent_micro_usd = 0;
            self.unknown_billing = 0;
        }
    }

    fn reserved_total(&self, lane: Option<Lane>) -> u64 {
        self.reserved
            .values()
            .filter(|r| lane.is_none_or(|l| r.lane == l))
            .fold(0u64, |a, r| a.saturating_add(r.micro_usd))
    }

    pub fn committed(&self) -> u64 {
        self.spent_micro_usd
            .saturating_add(self.reserved_total(None))
    }

    pub fn state(&self, day: u64, limits: &Limits) -> State {
        let mut l = self.clone();
        l.roll(day);
        let committed = l.committed();
        if committed >= limits.daily_micro_usd {
            State::Exhausted
        } else if committed.saturating_mul(100)
            >= limits
                .daily_micro_usd
                .saturating_mul(limits.background_stop_percent)
            || l.background_spent_micro_usd
                .saturating_add(l.reserved_total(Some(Lane::Background)))
                >= limits.background_micro_usd
        {
            State::BackgroundPaused
        } else {
            State::Normal
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reserve(
        &mut self,
        id: &str,
        lane: Lane,
        model: &str,
        price: Price,
        input_upper_tokens: u64,
        max_output_tokens: u64,
        day: u64,
        limits: &Limits,
    ) -> Result<u64, BudgetError> {
        self.roll(day);
        if self.reserved.contains_key(id) {
            return Err(BudgetError::Duplicate);
        }
        if self.reserved.len() >= MAX_RESERVATIONS {
            return Err(BudgetError::TooManyInflight);
        }
        let amount = price.cost(input_upper_tokens, max_output_tokens);
        let after = self.committed().saturating_add(amount);
        if after > limits.daily_micro_usd {
            return Err(BudgetError::Exhausted);
        }
        if lane == Lane::Background {
            let bg_after = self
                .background_spent_micro_usd
                .saturating_add(self.reserved_total(Some(Lane::Background)))
                .saturating_add(amount);
            if after.saturating_mul(100)
                > limits
                    .daily_micro_usd
                    .saturating_mul(limits.background_stop_percent)
                || bg_after > limits.background_micro_usd
            {
                return Err(BudgetError::BackgroundPaused);
            }
        }
        self.reserved.insert(
            id.into(),
            Reservation {
                lane,
                micro_usd: amount,
                model: model.into(),
                price,
            },
        );
        Ok(amount)
    }

    /// Settle a dispatched request. Provider usage may exceed the estimate; the
    /// actual figure is charged either way.
    pub fn settle(&mut self, id: &str, usage: Option<(u64, u64)>) -> Option<Settled> {
        let r = self.reserved.remove(id)?;
        let (charge, settled) = match usage {
            Some((i, o)) => {
                let c = r.price.cost(i, o);
                (c, Settled::Usage(c))
            }
            None => {
                self.unknown_billing = self.unknown_billing.saturating_add(1);
                (r.micro_usd, Settled::Unknown(r.micro_usd))
            }
        };
        self.spent_micro_usd = self.spent_micro_usd.saturating_add(charge);
        if r.lane == Lane::Background {
            self.background_spent_micro_usd =
                self.background_spent_micro_usd.saturating_add(charge);
        }
        Some(settled)
    }

    /// Only for a request that provably never reached the transport.
    pub fn release(&mut self, id: &str) -> bool {
        self.reserved.remove(id).is_some()
    }

    /// After a restart nothing is known about in-flight requests: charge them.
    pub fn recover(&mut self) {
        let ids: Vec<String> = self.reserved.keys().cloned().collect();
        for id in ids {
            self.settle(&id, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sol() -> Price {
        table_price("gpt-6.1-sol").unwrap()
    }

    #[test]
    fn design_arithmetic_example() {
        // 100 requests x (2000 in, 500 out) on Sol is about 0.90 USD/day.
        let one = sol().cost(2000, 500);
        assert_eq!(one, 4000 + 5000);
        assert_eq!(one * 100, 900_000);
        // Each side rounds up: estimates never undercount.
        assert_eq!(table_price("gpt-6-luna").unwrap().cost(1, 1), 2);
        assert!(table_price("unknown-model").is_none());
    }

    #[test]
    fn reserve_settle_and_unknown_billing() {
        let limits = Limits::default();
        let mut l = Ledger::new(1);
        let r = l
            .reserve(
                "a",
                Lane::User,
                "gpt-6.1-sol",
                sol(),
                8000,
                4096,
                1,
                &limits,
            )
            .unwrap();
        assert_eq!(r, 16_000 + 40_960);
        assert_eq!(l.committed(), r);
        assert_eq!(
            l.settle("a", Some((1200, 300))),
            Some(Settled::Usage(2400 + 3000))
        );
        assert_eq!(l.spent_micro_usd, 5400);
        l.reserve(
            "b",
            Lane::User,
            "gpt-6.1-sol",
            sol(),
            8000,
            4096,
            1,
            &limits,
        )
        .unwrap();
        // Timeout after dispatch: may have billed, keep the whole reservation.
        assert_eq!(l.settle("b", None), Some(Settled::Unknown(r)));
        assert_eq!(l.unknown_billing, 1);
        assert_eq!(l.settle("b", None), None);
        l.reserve("c", Lane::User, "gpt-6.1-sol", sol(), 10, 10, 1, &limits)
            .unwrap();
        assert!(l.release("c"));
        assert_eq!(l.spent_micro_usd, 5400 + r);
    }

    /// A17: near the limit background stops first; explicit user turns continue
    /// until the hard limit; nothing exceeds it.
    #[test]
    fn background_stops_at_eighty_percent_user_continues_until_limit() {
        let limits = Limits {
            daily_micro_usd: 100_000,
            background_micro_usd: 100_000,
            background_stop_percent: 80,
        };
        let mut l = Ledger::new(1);
        l.spent_micro_usd = 79_000;
        let p = Price {
            input_micro_usd_per_mtok: 1_000_000,
            output_micro_usd_per_mtok: 0,
        };
        assert_eq!(
            l.reserve("bg", Lane::Background, "m", p, 2000, 0, 1, &limits),
            Err(BudgetError::BackgroundPaused)
        );
        assert_eq!(l.state(1, &limits), State::Normal);
        l.reserve("u1", Lane::User, "m", p, 2000, 0, 1, &limits)
            .unwrap();
        assert_eq!(l.state(1, &limits), State::BackgroundPaused);
        assert_eq!(
            l.reserve("u2", Lane::User, "m", p, 19_001, 0, 1, &limits),
            Err(BudgetError::Exhausted)
        );
        l.reserve("u2", Lane::User, "m", p, 19_000, 0, 1, &limits)
            .unwrap();
        assert_eq!(l.state(1, &limits), State::Exhausted);
        // A new day resets settled totals; outstanding reservations still count.
        assert_eq!(l.state(2, &limits), State::Normal);
        assert_eq!(
            l.reserve("u3", Lane::User, "m", p, 79_001, 0, 2, &limits),
            Err(BudgetError::Exhausted)
        );
        l.settle("u1", Some((0, 0)));
        l.settle("u2", Some((0, 0)));
        l.reserve("u3", Lane::User, "m", p, 79_001, 0, 2, &limits)
            .unwrap();
    }

    #[test]
    fn background_sub_budget_is_separate() {
        let limits = Limits::default();
        let mut l = Ledger::new(1);
        let p = Price {
            input_micro_usd_per_mtok: 1_000_000,
            output_micro_usd_per_mtok: 0,
        };
        l.reserve("bg1", Lane::Background, "m", p, 90_000, 0, 1, &limits)
            .unwrap();
        assert_eq!(
            l.reserve("bg2", Lane::Background, "m", p, 10_001, 0, 1, &limits),
            Err(BudgetError::BackgroundPaused)
        );
        assert_eq!(
            l.reserve("bg1", Lane::User, "m", p, 1, 0, 1, &limits),
            Err(BudgetError::Duplicate)
        );
    }

    #[test]
    fn restart_charges_inflight_and_round_trips() {
        let limits = Limits::default();
        let mut l = Ledger::new(7);
        let r = l
            .reserve("x", Lane::User, "gpt-6.1-sol", sol(), 100, 100, 7, &limits)
            .unwrap();
        let bytes = serde_json::to_vec(&l).unwrap();
        let mut back: Ledger = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(back, l);
        back.recover();
        assert!(back.reserved.is_empty());
        assert_eq!(back.spent_micro_usd, r);
        assert_eq!(back.unknown_billing, 1);
    }
}
