//! banto-alarm: 警報サーバー（#1439・#725）の状態機械の芯（設計:
//! `docs/alarm-server/alarm-server-design.md` §4）。
//!
//! temp-scada の `crates/scada-alarm`（commit `a6744ff2`）を名前だけ改めて写した物
//! （段階3-A。temp-scada の `docs/design/runtime/alarm-stage3-design.md` §4）。公開の
//! API・振る舞い・試験は写し元と同じ。temp-scada は切替（設計書 §8）までは自分の写しを
//! 使い、切替の後に写しを消す（temp-scada に新しい判定は足さない）。
//!
//! 写し元との差分（temp-scada へは戻さない。設計書 §6「P4c-1 で決めたこと」）:
//! `Input::Ack`・`EventKind::Acked` に押した人のアカウントの id（`account_id:
//! Option<i64>`）を足した（#1439 P4c-1、2026-12-09）。続けて使い回さないアカウントの
//! 識別子（`account_uid: Option<String>`。host の DB を戻して id の採番が戻っても別人と
//! 重ならない物）を足した（#1439 P4c-2、2026-12-09）。`None` のときの serde の形は写し元と
//! 同じ。#1527 でさらに、ACK の経路・SCADA の利用者の申告 id・端末名・確認済みキーの
//! id とラベルを追加した。これらも None ならイベントの JSON に出さない。
//! #1620 で確認の要求 ID（`request_id`）を足した（扱いは同じ。判定には使わない）。
//! #1620 で、整数のワードの 1 ビットを発生元にする `Source::Bit` の `bit` と、型の幅
//! `Sample::int_bits` を足した。`bit` が None の定義の判定・評価の鍵・JSON の形は同じ。
//!
//! 入出力を持たない純粋な状態機械。`Engine::step(時刻, 入力)` が次の状態とイベントを返し、
//! host が警報 DB に書けたら `Engine::commit` で確定する。時刻・新しい occurrence の id・
//! session の世代番号は host が渡し、crate は時計・乱数・番号の採番元を持たない（Engine の
//! 変更の連番だけは状態の一部として持つ）。全遷移の正本は
//! `tests/fixtures/alarm-cases.json`（temp-scada の `examples/alarm-cases.json` と同じ中身）。

mod engine;
mod spec;
mod state;

pub use engine::{
    AckOutcome, Condition, DefineError, EndReason, Engine, Event, EventKind, Input, Judgement, Now,
    OccurrenceIds, Session, Sound, StepError, Transition,
};
pub use spec::{AckMode, ConditionSpec, LimitKind, Source, SpecError, MAX_BIT_INDEX, MAX_DELAY_MS};
pub use state::{
    ConditionState, DisplayState, EngineUnavailable, LastState, Observation, OrderKey, Quality,
    Sample, TagValue, Timer, Unavailable,
};
