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

/// Standard short-context text prices (USD per 1M tokens).
pub const PRICE_VERSION: &str = "openai-standard-text-2026-11-30";
pub const MAX_RESERVATIONS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input_micro_usd_per_mtok: u64,
    pub output_micro_usd_per_mtok: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CachePrice>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CachePrice {
    pub read_micro_usd_per_mtok: u64,
    pub write_30m_micro_usd_per_mtok: u64,
    pub write_12h_micro_usd_per_mtok: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write_30m: u64,
    pub cache_write_12h: u64,
}

pub fn table_price(model: &str) -> Option<Price> {
    let (i, r, w30, w12, o) = match model {
        "gpt-6-luna" => (100_000, 10_000, 125_000, 250_000, 500_000),
        "gpt-6.1-sol" | "gpt-6.2-sol" => (2_000_000, 100_000, 2_500_000, 5_000_000, 10_000_000),
        "gpt-6-astra" => (10_000_000, 1_000_000, 12_500_000, 25_000_000, 50_000_000),
        "gpt-6.2-astra" => (8_000_000, 400_000, 10_000_000, 20_000_000, 40_000_000),
        _ => return None,
    };
    Some(Price {
        input_micro_usd_per_mtok: i,
        output_micro_usd_per_mtok: o,
        cache: Some(CachePrice {
            read_micro_usd_per_mtok: r,
            write_30m_micro_usd_per_mtok: w30,
            write_12h_micro_usd_per_mtok: w12,
        }),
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

    pub fn upper_bound(self, input: u64, output: u64) -> u64 {
        let input_rate = self.cache.map_or(self.input_micro_usd_per_mtok, |cache| {
            self.input_micro_usd_per_mtok
                .max(cache.read_micro_usd_per_mtok)
                .max(cache.write_30m_micro_usd_per_mtok)
                .max(cache.write_12h_micro_usd_per_mtok)
        });
        // Each of four input categories may round up to a whole micro-dollar.
        let rounding = if self.cache.is_some() {
            input.min(4).saturating_sub(1)
        } else {
            0
        };
        cost(input, input_rate)
            .saturating_add(rounding)
            .saturating_add(cost(output, self.output_micro_usd_per_mtok))
    }

    fn reported_cost(self, usage: TokenUsage) -> Option<u64> {
        let ordinary = usage
            .input
            .checked_sub(usage.cache_read)?
            .checked_sub(usage.cache_write_30m)?
            .checked_sub(usage.cache_write_12h)?;
        if ordinary == usage.input {
            return Some(self.cost(ordinary, usage.output));
        }
        let cache = self.cache?;
        Some(
            self.cost(ordinary, usage.output)
                .saturating_add(cost(usage.cache_read, cache.read_micro_usd_per_mtok))
                .saturating_add(cost(
                    usage.cache_write_30m,
                    cache.write_30m_micro_usd_per_mtok,
                ))
                .saturating_add(cost(
                    usage.cache_write_12h,
                    cache.write_12h_micro_usd_per_mtok,
                )),
        )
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
    pub monthly_micro_usd: Option<u64>,
    pub background_micro_usd: u64,
    /// Background requests stop once committed spend reaches this share of the day.
    pub background_stop_percent: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            daily_micro_usd: 2_000_000,
            monthly_micro_usd: None,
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
    #[serde(default)]
    pub price_version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    pub schema: u32,
    pub price_version: String,
    /// Local day number the totals belong to (caller-defined, e.g. unix day).
    pub day: u64,
    pub spent_micro_usd: u64,
    #[serde(default)]
    pub month: u64,
    #[serde(default)]
    pub monthly_spent_micro_usd: u64,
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

/// Convert Unix days to a Gregorian month index. The March-based era
/// decomposition keeps leap days in the last month of a year.
fn month_index(day: u64) -> u64 {
    let day = day.min(100_000_000) + 719_468;
    let day_of_era = day % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    (day / 146_097 * 400 + year_of_era) * 12 + month_from_march + 2
}

impl Ledger {
    pub fn new(day: u64) -> Self {
        Self {
            schema: 1,
            price_version: PRICE_VERSION.into(),
            day,
            month: month_index(day),
            ..Self::default()
        }
    }

    /// Outstanding reservations always count against today: they may still bill.
    pub fn roll(&mut self, day: u64) {
        if self.month == 0 {
            // A v1 ledger kept only the last recorded day. Carry that spend
            // into the new monthly counter when it belongs to this month.
            self.month = month_index(self.day);
            self.monthly_spent_micro_usd = self.spent_micro_usd;
        }
        let month = month_index(day);
        if month > self.month {
            self.month = month;
            self.monthly_spent_micro_usd = 0;
        }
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

    pub fn monthly_committed(&self) -> u64 {
        self.monthly_spent_micro_usd
            .saturating_add(self.reserved_total(None))
    }

    pub fn state(&self, day: u64, limits: &Limits) -> State {
        let mut l = self.clone();
        l.roll(day);
        let committed = l.committed();
        if committed >= limits.daily_micro_usd
            || limits
                .monthly_micro_usd
                .is_some_and(|limit| l.monthly_committed() >= limit)
        {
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
        let amount = price.upper_bound(input_upper_tokens, max_output_tokens);
        let after = self.committed().saturating_add(amount);
        if after > limits.daily_micro_usd
            || limits
                .monthly_micro_usd
                .is_some_and(|limit| self.monthly_committed().saturating_add(amount) > limit)
        {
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
        self.price_version = if table_price(model) == Some(price) {
            PRICE_VERSION
        } else {
            "custom-standard-text-v1"
        }
        .into();
        self.reserved.insert(
            id.into(),
            Reservation {
                lane,
                micro_usd: amount,
                model: model.into(),
                price,
                price_version: self.price_version.clone(),
            },
        );
        Ok(amount)
    }

    /// Settle a dispatched request. Provider usage may exceed the estimate; the
    /// actual figure is charged either way.
    pub fn settle(&mut self, id: &str, usage: Option<(u64, u64)>) -> Option<Settled> {
        self.settle_usage(
            id,
            usage.map(|(input, output)| TokenUsage {
                input,
                output,
                ..TokenUsage::default()
            }),
        )
    }

    pub fn settle_usage(&mut self, id: &str, usage: Option<TokenUsage>) -> Option<Settled> {
        let r = self.reserved.remove(id)?;
        let (charge, settled) = match usage.and_then(|usage| r.price.reported_cost(usage)) {
            Some(c) => (c, Settled::Usage(c)),
            None => {
                self.unknown_billing = self.unknown_billing.saturating_add(1);
                (r.micro_usd, Settled::Unknown(r.micro_usd))
            }
        };
        self.spent_micro_usd = self.spent_micro_usd.saturating_add(charge);
        self.monthly_spent_micro_usd = self.monthly_spent_micro_usd.saturating_add(charge);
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
    fn distinct_cache_categories_use_total_write_rates_once() {
        let price = table_price("gpt-6.2-sol").unwrap();
        let usage = TokenUsage {
            input: 12_000,
            output: 500,
            cache_read: 4_000,
            cache_write_30m: 3_000,
            cache_write_12h: 4_000,
        };
        assert_eq!(
            price.reported_cost(usage),
            Some(2_000 + 400 + 7_500 + 20_000 + 5_000)
        );
        assert!(
            price.upper_bound(usage.input, usage.output) >= price.reported_cost(usage).unwrap()
        );
        assert!(price
            .reported_cost(TokenUsage { input: 1, ..usage })
            .is_none());
    }

    #[test]
    fn monthly_limit_includes_unknown_and_pending_cost_across_days() {
        // Jan 1, Jan 31 and Feb 1 of 1970.
        assert_eq!(month_index(0), month_index(30));
        assert_eq!(month_index(31), month_index(0) + 1);
        let mut ledger = Ledger::new(0);
        let limits = Limits {
            monthly_micro_usd: Some(1_000),
            ..Limits::default()
        };
        let price = Price {
            input_micro_usd_per_mtok: 1_000_000,
            output_micro_usd_per_mtok: 0,
            cache: None,
        };
        ledger
            .reserve("a", Lane::User, "m", price, 600, 0, 0, &limits)
            .unwrap();
        ledger.settle("a", None);
        assert_eq!(
            ledger.reserve("b", Lane::User, "m", price, 500, 0, 30, &limits),
            Err(BudgetError::Exhausted)
        );
        ledger
            .reserve("c", Lane::User, "m", price, 500, 0, 31, &limits)
            .unwrap();
        assert_eq!(
            ledger.reserve("d", Lane::User, "m", price, 501, 0, 31, &limits),
            Err(BudgetError::Exhausted)
        );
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
        assert_eq!(r, 40_000 + 3 + 40_960);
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
            monthly_micro_usd: None,
            background_micro_usd: 100_000,
            background_stop_percent: 80,
        };
        let mut l = Ledger::new(1);
        l.spent_micro_usd = 79_000;
        let p = Price {
            input_micro_usd_per_mtok: 1_000_000,
            output_micro_usd_per_mtok: 0,
            cache: None,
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
            cache: None,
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
