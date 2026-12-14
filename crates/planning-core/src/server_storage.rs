//! Central `planning-server` local persistence boundary.
//!
//! Ordinary Research is owned by the server. This sink intentionally drops every
//! local entity and settings delta: server mode has no device-local workspace
//! database to write.

use crate::domain::Store;
use crate::persistence_journal::{CommitSink, StagedGroup};
use std::path::PathBuf;

/// Paths and identity for a server session.
#[derive(Clone, Debug)]
pub struct ServerLocalSession {
    pub data_dir: PathBuf,
    pub workspace: u64,
    pub local_store: Store,
}

pub struct ServerStorage {
    workspace: u64,
}

impl ServerStorage {
    pub fn new(session: &ServerLocalSession) -> Result<Self, String> {
        Ok(Self {
            workspace: session.workspace,
        })
    }
}

impl CommitSink for ServerStorage {
    fn commit(&mut self, group: &StagedGroup) -> Result<(), String> {
        if group.workspace() != self.workspace {
            return Err("server storage workspace identity changed".into());
        }
        Ok(())
    }
}
