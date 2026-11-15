//! The `cortana` CLI's argument definitions and command implementations.
//! `main.rs` parses the arguments and dispatches into these modules.

use crate::*;

mod acl;
mod args;
mod audit;
mod connector;
mod connector_supervisor;
mod identity;
mod ingest;
mod maintenance;
mod memory;
mod models;
mod query;
mod services;
mod source_removal;
mod sources;
mod sync;
mod sync_bundle;
mod team;

pub(crate) use self::{
    acl::*, args::*, audit::*, connector::*, connector_supervisor::*, identity::*, ingest::*,
    maintenance::*, memory::*, models::*, query::*, services::*, sources::*, sync::*,
    sync_bundle::*, team::*,
};
pub(crate) use source_removal::*;

#[cfg(test)]
mod tests;
