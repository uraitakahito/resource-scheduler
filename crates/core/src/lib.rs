//! resource-scheduler の純粋な計算。DB も網も持たない。
//!
//! - [`asks`] は、計測に送る問いの表。
//! - [`freshness`] は、測った値 1 つが、判じに使えるほど新しいかの読み。
//! - [`lines`] は、判じに使う線の値の組。
//! - [`permit`] は、CPU の割り当てを置いてよいかの判じ。
//! - [`run`] は、回を始めてよいかの判じ。
//! - [`state`] は、値の出どころごとの新しさと、全体が使えるか。
//!
//! 割り当てを自動で出してよいかの判じは、後の PR で足す。

pub mod asks;
pub mod freshness;
pub mod lines;
pub mod permit;
pub mod run;
pub mod state;
