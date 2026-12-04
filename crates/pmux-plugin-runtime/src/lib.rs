// SPDX-License-Identifier: MIT
//! Native host for versioned contained components. No WASI imports are linked.

mod component;

pub use component::{out_of_fuel, ActiveComponent, ActivityProvider, PreparedComponent, Runtime};
