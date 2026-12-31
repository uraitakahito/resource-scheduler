//! resource-scheduler の純粋な計算。DB も網も持たない。
//!
//! - [`asks`] は、計測に送る問いの表。
//! - [`freshness`] は、測った値 1 つが、判じに使えるほど新しいかの読み。
//! - [`lines`] は、判じに使う線の値の組。
//! - [`patrol`] は、見回りの境の値と、心拍の読み。
//! - [`permit`] は、CPU の割り当てを置いてよいかの判じ。
//! - [`queue`] は、頼みの列: 頼みを、自動で割り当ててよいかの判じ。
//! - [`run`] は、回を始めてよいかの判じ。
//! - [`state`] は、値の出どころごとの新しさと、全体が使えるか。

pub mod asks;
pub mod freshness;
pub mod lines;
pub mod patrol;
pub mod permit;
pub mod queue;
pub mod run;
pub mod state;
