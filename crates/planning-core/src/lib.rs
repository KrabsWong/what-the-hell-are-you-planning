//! Pure domain, persistence, scheduling, and protocol types.
//!
//! This crate has no UI toolkit and no HTTP server dependency. The macOS
//! desktop application and the central server both build on it. Agent process
//! execution, publishing, and notification delivery live in `agent-runtime`.

pub mod appearance;
pub mod archive_delete;
pub mod archive_presentation;
pub mod attachments;
pub mod automation;
pub mod automation_activity;
pub mod automation_execution;
pub mod automation_policy;
pub mod automation_runtime;
pub mod automation_schedule;
pub mod batch;
pub mod codex;
pub mod dispatch_intent;
pub mod display_order;
pub mod domain;
pub mod domain_command;
pub mod domain_tracked;
pub mod execution_eligibility;
pub mod execution_status;
pub mod goal_steps;
pub mod history_reader;
pub mod i18n;
mod i18n_catalog;
mod i18n_catalog_audit_automation;
mod i18n_catalog_audit_core;
mod i18n_catalog_audit_domain;
mod i18n_catalog_automation;
mod i18n_catalog_core;
mod i18n_catalog_domain;
mod i18n_catalog_export;
pub mod legacy_execution_migration;
pub mod material_verify;
pub mod model_profiles;
pub mod navigation_state;
pub mod notification;
pub mod opencode;
pub mod persistence;
pub mod persistence_journal;
pub mod persistence_live;
pub mod persistence_metrics;
pub mod persistence_worker;
pub mod project_planning;
pub mod recovery_state;
pub mod remote_api;
pub mod remote_config;
pub mod remote_storage;
pub mod report_publish;
pub mod request_planning;
pub mod research;
pub mod research_input;
pub mod research_prompt;
pub mod result_presentation;
pub mod retries;
pub mod run_errors;
pub mod scheduler;
pub mod scoped_domain;
pub mod scoped_edit;
pub mod scoped_material;
pub mod scoped_settings;
pub mod session_lock;
pub mod sqlite_storage;
pub mod sqlite_v4;
pub mod time_display;
pub mod workflow;
pub mod workspace;

pub mod server_protocol;
pub mod server_storage;
