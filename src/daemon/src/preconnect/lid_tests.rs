//! 开盖在仓与出仓预连接的行为测试。
//!
//! 接口契约：`observe` 仅在确认“已出仓”（`!both_in_case` 且至少一只非充电耳机
//! 上报电量）时返回 `true`，在“开盖仍在仓”（`both_in_case == true`）阶段绝不
//! 抢连，避免 PC 占住 Slot #1 阻断 iPhone 自动回连。
//! 本文件自带 fixture，不依赖 `preconnect.rs` 内其他测试模块的辅助函数。

use super::*;
use std::time::{Duration, Instant};

const MODEL: u16 = 0x200E;

fn at_ms(t: Instant, ms: u64) -> Instant {
    t + Duration::from_millis(ms)
}

/// 开盖、两耳都在仓，仓电量与两耳电量均有效。
fn lid_open_in_case() -> ProximityData {
    ProximityData {
        model_id: MODEL,
        lid_open: true,
        both_in_case: true,
        case: Some(88),
        left: Some(97),
        right: Some(96),
        ..Default::default()
    }
}

/// 合盖、两耳在仓；电量同样有效。
fn lid_closed_in_case() -> ProximityData {
    ProximityData {
        lid_open: false,
        ..lid_open_in_case()
    }
}

/// 开盖、已取出一只耳（不在仓、未充电）。
fn ear_out() -> ProximityData {
    ProximityData {
        model_id: MODEL,
        lid_open: true,
        both_in_case: false,
        case: Some(88),
        left: Some(90),
        right: Some(95),
        ..Default::default()
    }
}

#[test]
fn closed_lid_in_case_never_fires() {
    let (t, mut p) = (Instant::now(), Preconnect::default());
    assert!((0..20).all(|i| !p.observe(at_ms(t, i * 300), &lid_closed_in_case(), true)));
}

#[test]
fn lid_open_in_case_never_fires_and_ear_out_fires_immediately_once() {
    let (t, mut p) = (Instant::now(), Preconnect::default());
    // 缺仓电量或仓电量齐全时，只要两耳仍在仓就不得提前抢占 Slot #1
    let mut no_case = lid_open_in_case();
    no_case.case = None;
    assert!(!p.observe(at_ms(t, 0), &no_case, true));
    assert!(!p.observe(at_ms(t, 200), &no_case, true));
    assert!((0..10).all(|i| !p.observe(at_ms(t, 400 + i * 200), &lid_open_in_case(), true)));
    // 真正取出耳机：首帧即触发一次，且后续帧不重复
    assert!(p.observe(at_ms(t, 2600), &ear_out(), true));
    assert!((0..12).all(|i| !p.observe(at_ms(t, 2800 + i * 200), &ear_out(), true)));
}

#[test]
fn cancel_pending_exit_rearms_when_buds_return_to_case() {
    let (t, mut p) = (Instant::now(), Preconnect::default());
    assert!(p.observe(at_ms(t, 0), &ear_out(), true));
    // 在 2.5s 手机优先让路窗口内又放回充电仓，取消待建链并立刻重武装
    p.cancel_pending_exit();
    assert!(!p.observe(at_ms(t, 500), &lid_open_in_case(), true));
    // 再次取出耳机：无需等待 3s 回仓稳定期即可再次触发一次
    assert!(p.observe(at_ms(t, 1200), &ear_out(), true));
    assert!(!p.observe(at_ms(t, 1400), &ear_out(), true));
}

#[test]
fn stable_in_case_with_open_lid_rearms_next_exit() {
    let (t, mut p) = (Instant::now(), Preconnect::default());
    assert!(p.observe(at_ms(t, 0), &ear_out(), true));
    // 单帧偶发在仓不得重置
    assert!(!p.observe(at_ms(t, 800), &lid_open_in_case(), true));
    assert!(!p.observe(at_ms(t, 1000), &ear_out(), true));
    // 稳定回仓 >= 3s（即使保持开盖）后重置 lid_was_open 与 attempt
    assert!(!p.observe(at_ms(t, 2000), &lid_open_in_case(), true));
    assert!(!p.observe(at_ms(t, 5100), &lid_open_in_case(), true));
    // 下一次真正取耳在首帧触发且只触发一次
    assert!(p.observe(at_ms(t, 5400), &ear_out(), true));
    assert!((0..6).all(|i| !p.observe(at_ms(t, 5600 + i * 200), &ear_out(), true)));
}

#[test]
fn ineligible_never_fires() {
    let (t, mut p) = (Instant::now(), Preconnect::default());
    assert!((0..10).all(|i| !p.observe(at_ms(t, i * 200), &lid_open_in_case(), false)));
    assert!((0..10).all(|i| !p.observe(at_ms(t, 2000 + i * 200), &ear_out(), false)));
    // 恢复 eligible 后：取耳只触发一次
    let fired = (0..2)
        .filter(|&i| p.observe(at_ms(t, 4000 + i * 200), &ear_out(), true))
        .count();
    assert_eq!(fired, 1);
}
