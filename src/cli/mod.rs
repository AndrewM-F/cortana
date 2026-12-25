//! The `cortana` CLI's argument definitions and command implementations.
//! `main.rs` parses the arguments and dispatches into these modules.

use crate::*;

mod acl;
mod args;
mod audit;
pub(crate) mod connect;
mod connector;
mod connector_supervisor;
mod identity;
mod ingest;
mod maintenance;
mod memory;
mod model_activation;
mod models;
pub(crate) mod output;
pub(crate) mod principals;
mod query;
mod runtime;
mod runtime_environment;
mod runtime_environment_inventory;
mod runtime_environment_remove;
mod runtime_environment_store;
mod runtime_native;
mod runtime_process;
mod services;
mod source_removal;
mod sources;
mod sync;
mod sync_bundle;
mod team;

pub(crate) use self::{
    acl::*, args::*, audit::*, connector::*, connector_supervisor::*, identity::*, ingest::*,
    maintenance::*, memory::*, models::*, query::*, runtime::*, services::*, sources::*, sync::*,
    sync_bundle::*, team::*,
};
pub(crate) use source_removal::*;

#[cfg(test)]
mod tests;
