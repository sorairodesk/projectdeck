//! 枠の順番待ちに残した bot の文を渡してよいかを、外（deck-service）に聞く口（#773）。
//!
//! bot の停止と保護の範囲は deck-service が持つ。[`crate::ProcessPool`] はその中身を知らず、ここで聞くだけに
//! する。

use deck_api::RepoRef;

/// 許可。持っている間、停止は「閉じる」のを待つ。渡し終えたら捨てる。
pub trait Held {}
impl<T> Held for T {}
pub type Permit<'a> = Box<dyn Held + 'a>;

/// bot の実行を起こして文を渡してよいか。`repos` のどれか1つでも保護中なら
/// 起こさない。空なのは、リポジトリに属さないもの。
pub trait StartPermit: Send + Sync {
    /// 今の停止と保護の写しでは渡してよいか。ロックを取らず、並び順を決めるのだけに使う。渡してよいかは、必ず
    /// [`StartPermit::acquire`] で決める。
    fn allowed(&self, repos: &[RepoRef]) -> bool;
    /// 渡してよければ許可を返す。だめなら `None`。持っている間に、もう一度取らない。
    fn acquire<'a>(&'a self, repos: &[RepoRef]) -> Option<Permit<'a>>;
    /// 止まっていなければ許可を返す。保護は見ない（利用者が統括 dot に話した発言）。
    fn acquire_open(&self) -> Option<Permit<'_>>;
}

/// 常に許す（停止の仕組みにつながない使い方）。
pub(crate) struct AlwaysPermit;

impl StartPermit for AlwaysPermit {
    fn allowed(&self, _: &[RepoRef]) -> bool {
        true
    }

    fn acquire<'a>(&'a self, _: &[RepoRef]) -> Option<Permit<'a>> {
        Some(Box::new(()))
    }

    fn acquire_open(&self) -> Option<Permit<'_>> {
        Some(Box::new(()))
    }
}
