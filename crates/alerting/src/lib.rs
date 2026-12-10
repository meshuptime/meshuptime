//! Alerting (design Part A): automatic incidents from monitor health, and (later) the
//! notifications they cause.

pub mod dispatch;
pub mod limits;
pub mod outbox;
pub mod providers;
pub mod reconcile;
