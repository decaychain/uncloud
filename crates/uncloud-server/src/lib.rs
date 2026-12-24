pub mod backup;
pub mod config;
pub mod db;
pub mod error;
pub mod finance_duplicates;
pub mod finance_import;
pub mod finance_rules;
pub mod frontend;
pub mod mcp;
pub mod middleware;
pub mod migrate;
pub mod models;
pub mod processing;
pub mod routes;
pub mod services;
pub mod storage;
pub mod supervisor;

use mongodb::Database;

use config::Config;
use services::{
    AuthService, EventService, MailService, RescanService, SearchService, StorageService, SyncLog,
};

pub struct AppState {
    pub config: Config,
    pub db: Database,
    pub auth: AuthService,
    pub storage: StorageService,
    pub events: EventService,
    pub processing: processing::ProcessingService,
    pub search: SearchService,
    pub rescan: RescanService,
    pub sync_log: SyncLog,
    pub http_client: reqwest::Client,
    pub mail: MailService,
}
