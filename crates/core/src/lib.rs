//! resource-scheduler の純粋な計算。DB も網も持たない。
//!
//! 今あるのは、測った値が判じに使えるほど新しいかの読み（[`freshness`]）だけ。
//! 割り当てを出してよいかの判じは、後の段で足す。

pub mod freshness;
