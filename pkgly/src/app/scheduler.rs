// ABOUTME: Runs periodic background maintenance jobs for repositories.
// ABOUTME: Ticks frequently while individual jobs decide their own due cadence.
use chrono::Utc;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::app::Pkgly;

/// Background scheduler loop for periodic maintenance tasks.
///
/// This is intentionally generic so other repository lifecycle jobs can be added over time.
pub fn start_background_scheduler(site: Pkgly) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        // `interval` yields an immediate tick; consume it to delay the first run.
        interval.tick().await;
        loop {
            interval.tick().await;
            let now = Utc::now();

            match crate::repository::deb::scheduler::deb_proxy_scheduler_tick(site.clone(), now)
                .await
            {
                Ok(summary) => {
                    if summary.started > 0 || summary.skipped_running > 0 || summary.failed > 0 {
                        info!(?summary, "Background scheduler tick completed");
                    }
                }
                Err(err) => {
                    warn!(error = %err, "Background scheduler tick failed");
                }
            }

            match crate::repository::retention::scheduler::package_retention_scheduler_tick(
                site.clone(),
                now,
            )
            .await
            {
                Ok(summary) => {
                    if summary.started > 0 || summary.skipped_running > 0 || summary.failed > 0 {
                        info!(?summary, "Package retention scheduler tick completed");
                    }
                }
                Err(err) => {
                    warn!(error = %err, "Package retention scheduler tick failed");
                }
            }

            match crate::app::storage_usage::storage_usage_scheduler_tick(site.clone(), now).await {
                Ok(summary) => {
                    let should_log = summary.refreshed > 0
                        || summary.missing_repository > 0
                        || summary.failed > 0;
                    if should_log {
                        info!(?summary, "Storage usage scheduler tick completed");
                    }
                }
                Err(err) => {
                    warn!(error = %err, "Storage usage scheduler tick failed");
                }
            }

            match crate::repository::terraform::tickets::delete_expired_tickets(&site.database)
                .await
            {
                Ok(removed) if removed > 0 => {
                    info!(removed, "Cleaned up expired Terraform download tickets");
                }
                Ok(_) => {}
                Err(err) => {
                    warn!(error = %err, "Failed to clean up expired Terraform download tickets");
                }
            }
        }
    })
}
