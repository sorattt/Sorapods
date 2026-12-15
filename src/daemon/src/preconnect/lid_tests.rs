//! 开盖在仓预连接的行为测试。
//!
//! 接口契约：`observe` 返回是否“新发起”一次连接；`failed` 通知上一次连接超时。
//! 本文件自带 fixture，不依赖 `preconnect.rs` 内其他测试模块的辅助函数。

use super::*;
use std::time::{Duration, Instant};

const MODEL: u16 = 0x200E;

fn at_ms(t: Instant, ms: u64) -> Instant {
    t + Duration::from_millis(ms)
}

/// 开盖、两耳都在仓，仓电量与左耳电量均有效。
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

/// 合盖、两耳在仓；电量同样有效，用来证明触发条件是开盖。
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
fn lid_open_in_case_fires_once_by_next_frame() {
    let (t, mut p) = (Instant::now(), Preconnect::default());
    // 缺仓电量：不满足“有效仓电量 + 任意耳电量”
    let mut no_case = lid_open_in_case();
    no_case.case = None;
    assert!(!p.observe(at_ms(t, 0), &no_case, true));
    assert!(!p.observe(at_ms(t, 200), &no_case, true));
    // 数据齐备后，最迟次帧（200ms 内）发起一次
    let fired = (0..2)
        .filter(|&i| p.observe(at_ms(t, 400 + i * 200), &lid_open_in_case(), true))
        .count();
    assert_eq!(fired, 1, "开盖在仓应在两帧内发起且只发起一次");
    // 仍在仓：不重复
    assert!((0..10).all(|i| !p.observe(at_ms(t, 1000 + i * 200), &lid_open_in_case(), true)));
}

#[test]
fn success_then_ear_out_does_not_refire() {
    let (t, mut p) = (Instant::now(), Preconnect::default());
    let fired = (0..3)
        .filter(|&i| p.observe(at_ms(t, i * 200), &lid_open_in_case(), true))
        .count();
    assert_eq!(fired, 1);
    // 成功/在途：随后取耳不得再触发
    assert!((0..12).all(|i| !p.observe(at_ms(t, 600 + i * 200), &ear_out(), true)));
}

#[test]
fn failed_in_case_gives_up_but_ear_out_confirms_once() {
    let (t, mut p) = (Instant::now(), Preconnect::default());
    let fired = (0..3)
        .filter(|&i| p.observe(at_ms(t, i * 200), &lid_open_in_case(), true))
        .count();
    assert_eq!(fired, 1);
    // 首次开盖请求 5.5s 后超时
    p.failed(at_ms(t, 5500));
    // 仍在仓：不再尝试
    assert!((0..8).all(|i| !p.observe(at_ms(t, 5700 + i * 200), &lid_open_in_case(), true)));
    // 随后取耳：两帧确认补一次
    assert!(!p.observe(at_ms(t, 7400), &ear_out(), true));
    assert!(p.observe(at_ms(t, 7600), &ear_out(), true));
    // 补发之后同样不重复
    assert!((0..6).all(|i| !p.observe(at_ms(t, 7800 + i * 200), &ear_out(), true)));
}

#[test]
fn ineligible_never_fires() {
    let (t, mut p) = (Instant::now(), Preconnect::default());
    assert!((0..10).all(|i| !p.observe(at_ms(t, i * 200), &lid_open_in_case(), false)));
    assert!((0..10).all(|i| !p.observe(at_ms(t, 2000 + i * 200), &ear_out(), false)));
    // 恢复 eligible 后行为不变：取耳两帧仍只补一次
    let fired = (0..2)
        .filter(|&i| p.observe(at_ms(t, 4000 + i * 200), &ear_out(), true))
        .count();
    assert_eq!(fired, 1);
}
