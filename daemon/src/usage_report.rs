//! Local, aggregate text budget snapshot. Never open Book for recovery,
//! access credentials or connect to the running coordinator.
use crate::{read_provider_config, storage, usage_ledger};
use companion_cognition::budget::{Ledger, Limits, State};
use serde::Serialize;
use std::{ffi::OsString, io, path::PathBuf};

#[derive(Serialize)]
struct Window {
    spent_micro_usd: u64,
    committed_micro_usd: u64,
    limit_micro_usd: Option<u64>,
    remaining_micro_usd: Option<u64>,
}

impl Window {
    fn new(spent: u64, committed: u64, limit: Option<u64>) -> Self {
        Self {
            spent_micro_usd: spent,
            committed_micro_usd: committed,
            limit_micro_usd: limit,
            remaining_micro_usd: limit.map(|cap| cap.saturating_sub(committed)),
        }
    }

    fn print(&self, label: &str) {
        print!("{label}　已记账 {} 美元", usd(self.spent_micro_usd));
        if let (Some(limit), Some(remaining)) = (self.limit_micro_usd, self.remaining_micro_usd) {
            println!("　限额 {} 美元　剩余 {} 美元", usd(limit), usd(remaining));
        } else {
            println!("　未设置限额");
        }
    }
}

fn usd(value: u64) -> String {
    format!("{}.{:06}", value / 1_000_000, value % 1_000_000)
}

#[derive(Serialize)]
struct Report {
    schema: u8,
    as_of_ms: u64,
    ledger_present: bool,
    ledger_day_ahead: bool,
    provider: &'static str,
    budget_state: Option<&'static str>,
    today: Window,
    month: Window,
    background_spent_today_micro_usd: u64,
    pending_reservations: usize,
    reserved_micro_usd: u64,
    unknown_billing_today: u32,
}

impl Report {
    fn snapshot(
        saved: Option<Ledger>,
        provider: &'static str,
        limits: Option<Limits>,
        now: u64,
    ) -> Self {
        let day = now / 86_400_000;
        let ledger_present = saved.is_some();
        let mut ledger = saved.unwrap_or_else(|| Ledger::new(day));
        // Calendar rollover affects only this copy. Outstanding reservations
        // count in both windows, including across a day or month boundary.
        ledger.roll(day);
        Self {
            schema: 1,
            as_of_ms: now,
            ledger_present,
            ledger_day_ahead: ledger.day > day,
            provider,
            budget_state: limits.map(|l| match ledger.state(day, &l) {
                State::Normal => "normal",
                State::BackgroundPaused => "background_paused",
                State::Exhausted => "exhausted",
            }),
            today: Window::new(
                ledger.spent_micro_usd,
                ledger.committed(),
                limits.map(|l| l.daily_micro_usd),
            ),
            month: Window::new(
                ledger.monthly_spent_micro_usd,
                ledger.monthly_committed(),
                limits.and_then(|l| l.monthly_micro_usd),
            ),
            background_spent_today_micro_usd: ledger.background_spent_micro_usd,
            pending_reservations: ledger.reserved.len(),
            reserved_micro_usd: ledger
                .reserved
                .values()
                .fold(0u64, |sum, item| sum.saturating_add(item.micro_usd)),
            unknown_billing_today: ledger.unknown_billing,
        }
    }

    fn print_zh(&self) {
        let provider = match self.provider {
            "configured" => "服务已配置",
            "disabled" => "配置已停用",
            _ => "未配置服务",
        };
        println!("Eva 文本用量 · 本地记录 · UTC · {provider}");
        if !self.ledger_present {
            println!("尚无用量记录。");
        }
        if self.ledger_day_ahead {
            println!("记录日期晚于系统日期，已保留原有金额。请检查系统时间。");
        }
        self.today.print("今日");
        self.month.print("本月");
        println!(
            "今日后台已记账 {} 美元。",
            usd(self.background_spent_today_micro_usd)
        );
        println!(
            "待结算 {} 笔，共预留 {} 美元。剩余额度已扣除预留。",
            self.pending_reservations,
            usd(self.reserved_micro_usd)
        );
        if self.unknown_billing_today > 0 {
            println!(
                "今日有 {} 笔用量未知，已按预留全额记账。",
                self.unknown_billing_today
            );
        }
        match self.budget_state {
            Some("exhausted") => println!("已达每日或每月预算上限。"),
            Some("background_paused") => println!("已达到后台请求的暂停阈值。"),
            _ => {}
        }
        println!("此处只显示本地估算，实际费用请以服务商账单为准。");
    }
}

pub fn run(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let usage = || io::Error::other("usage: jcompaniond --usage PRIVATE_PROFILE_DIRECTORY [--zh]");
    let path = PathBuf::from(arguments.next().ok_or_else(usage)?);
    let zh = match arguments.next() {
        None => false,
        Some(flag) if flag == "--zh" && arguments.next().is_none() => true,
        _ => return Err(usage()),
    };
    storage::check_private_dir(&path).map_err(|_| {
        io::Error::other(if zh {
            "请检查配置目录的所有者和 0700 权限。"
        } else {
            "check the profile directory, owner and 0700 permissions"
        })
    })?;
    let (provider, limits) = match read_provider_config(&path) {
        Err("provider_absent") => ("offline", None),
        Ok(config) if config.validate().is_ok() => (
            if config.enabled {
                "configured"
            } else {
                "disabled"
            },
            Some(config.budget_limits()),
        ),
        _ => {
            return Err(io::Error::other(if zh {
                "请检查 provider.json 的格式和权限。"
            } else {
                "check provider.json configuration and permissions"
            }))
        }
    };
    let saved = usage_ledger::read_snapshot(&path.join("usage-ledger.json")).map_err(|_| {
        io::Error::other(if zh {
            "无法读取用量记录。请保留 usage-ledger.json，检查格式和权限。"
        } else {
            "preserve usage-ledger.json and check its format and permissions"
        })
    })?;
    let report = Report::snapshot(saved, provider, limits, crate::unix_millis());
    if zh {
        report.print_zh();
    } else {
        println!("{}", serde_json::to_string(&report)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_cognition::budget::{table_price, Lane};

    const DAY: u64 = 86_400_000;

    #[test]
    fn utc_rollover_keeps_reservations_and_only_current_window_spend() {
        let mut ledger = Ledger::new(29);
        let limits = Limits::default();
        let amount = ledger
            .reserve(
                "private-turn",
                Lane::User,
                "private-model",
                table_price("gpt-6.1-sol").unwrap(),
                100,
                100,
                29,
                &limits,
            )
            .unwrap();
        ledger.month = 0; // Original schema carried only daily spend.
        ledger.spent_micro_usd = 4000;
        ledger.background_spent_micro_usd = 25;
        ledger.unknown_billing = 1;
        let january = Report::snapshot(Some(ledger.clone()), "configured", Some(limits), 30 * DAY);
        assert_eq!(january.today.spent_micro_usd, 0);
        assert_eq!(january.today.committed_micro_usd, amount);
        assert_eq!(january.background_spent_today_micro_usd, 0);
        assert_eq!(january.unknown_billing_today, 0);
        assert_eq!(january.month.committed_micro_usd, 4000 + amount);
        assert_eq!(january.month.remaining_micro_usd, None);
        let february = Report::snapshot(Some(ledger), "offline", None, 31 * DAY);
        assert_eq!(february.month.spent_micro_usd, 0);
        assert_eq!(february.month.committed_micro_usd, amount);
        assert_eq!(february.pending_reservations, 1);
        assert_eq!(february.reserved_micro_usd, amount);
        assert_eq!(february.budget_state, None);
        assert!(!serde_json::to_string(&february)
            .unwrap()
            .contains("private-"));
    }

    #[test]
    fn clock_rollback_preserves_totals_and_caps_never_underflow() {
        let mut ledger = Ledger::new(31);
        let limits = Limits {
            monthly_micro_usd: Some(4_000_000),
            ..Limits::default()
        };
        ledger.spent_micro_usd = 1_600_000;
        ledger.monthly_spent_micro_usd = 3_999_999;
        let read = |l| Report::snapshot(Some(l), "configured", Some(limits), 30 * DAY);
        let report = read(ledger.clone());
        assert!(report.ledger_day_ahead);
        assert_eq!(report.budget_state, Some("background_paused"));
        assert_eq!(report.today.remaining_micro_usd, Some(400_000));
        assert_eq!(report.month.remaining_micro_usd, Some(1));
        ledger.monthly_spent_micro_usd = u64::MAX;
        let report = read(ledger.clone());
        assert_eq!(report.budget_state, Some("exhausted"));
        assert_eq!(report.month.remaining_micro_usd, Some(0));
        ledger.spent_micro_usd = u64::MAX;
        assert_eq!(read(ledger).today.remaining_micro_usd, Some(0));
        assert_eq!(usd(u64::MAX), "18446744073709.551615");
        assert_eq!(usd(1), "0.000001");
    }
}
