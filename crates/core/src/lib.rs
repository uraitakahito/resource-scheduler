//! resource-scheduler の純粋な計算。DB も網も持たない。
//!
//! - [`asks`] は、計測に送る問いの表。
//! - [`freshness`] は、測った値 1 つが、判じに使えるほど新しいかの読み。
//! - [`state`] は、値の出どころごとの新しさと、全体が使えるか。
//!
//! 割り当てを出してよいかの判じは、後の段で足す。

pub mod asks;
pub mod freshness;
pub mod state;
