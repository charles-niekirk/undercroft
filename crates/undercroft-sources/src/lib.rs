//! Undercroft upstream source modules: clients, models and classifiers.
//!
//! Each upstream source lives in its own module and implements
//! [`undercroft_engine::Source`]. [`register`] adds all of them to the
//! engine's builder, and [`SourcesConfig`] carries what their constructors
//! need.
//!
//! # Adding a source
//!
//! 1. Add `pub mod <source>;` under the source's marker below.
//! 2. Add its construction line under its marker in [`register`]
//!    (`registry.rs`).
//!
//! Every source has its own marker, with a blank line between markers, so
//! parallel source PRs edit different lines and merge without conflicts.

mod config;
mod db;
mod registry;

pub use broadband::KEY_ENV as OFCOM_KEY_ENV;
pub use config::{
    ConfigError, Database, LONDON_DATAHUB_ENABLE_ENV, Overrides, PLANIT_ENABLE_ENV,
    POSTCODES_URL_ENV, SourcesConfig,
};
pub use epc::TOKEN_ENV as EPC_TOKEN_ENV;
pub use registry::{SourcesError, register};

// Source modules, in roadmap order. Add yours under its marker.

// 2.1 postcodes.io: the geocoder, not a fan-out source
pub mod postcodes;

// 2.2 planning constraints
pub mod planning;

// 2.3 live flood warnings
pub mod flood_live;

// 2.4 flood risk
pub mod flood_risk;

// 2.5 crime
pub mod crime;

// 3.2 EPC client, and (3.3) the EPC certificate source built on it
pub mod epc;

// 3.6 price paid
pub mod price_paid;

// 3.5 broadband
pub mod broadband;

// 4.2 ground hazards: coal mining
pub mod coal;

// 4.2 ground hazards: radon
pub mod radon;
// 4.4 EA extras: historic landfill, reservoir flood extents, coastal erosion
pub mod ea_environment;

// 4.3 deprivation
pub mod deprivation;

// 4.6 devolved flood: what NRW and SEPA share
pub mod devolved_flood;

// 4.6 devolved flood: Wales (NRW)
pub mod nrw_flood;

// 4.6 devolved flood: Scotland (SEPA)
pub mod sepa_flood;

// 4.5 road and rail noise
pub mod noise;
// 4.1 nearby planning applications: PlanIt and the London Planning Datahub
pub mod planning_applications;
