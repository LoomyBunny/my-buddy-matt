use std::sync::Arc;

use anyhow::{Context, Result};
use my_buddy_matt::config::Config;
use my_buddy_matt::{db, library, mixes, musicbrainz, routes, scan_lifecycle, up_next};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = Config::from_env()?;
    let pool = db::open(&config.data_dir).await?;
    let scan_options = library::ScanOptions {
        batch_size: config.scan_batch_size,
        batch_delay: config.scan_batch_delay,
        test_gate_dir: config.test_scan_gate_dir,
    };
    let up_next_options = up_next::UpNextOptions {
        batch_size: config.up_next_batch_size,
        candidate_limit: config.up_next_candidate_limit,
        batch_delay: config.up_next_batch_delay,
        test_gate_dir: config.test_up_next_gate_dir,
    };
    let mix_weights = mixes::MixWeights::from_env();
    let scan_scheduler = scan_lifecycle::ScanScheduler::new(
        pool.clone(),
        config.music_dir.clone(),
        scan_options,
        up_next_options,
        mix_weights.clone(),
        Arc::new(library::ScanCoordinator::new(false)),
        scan_lifecycle::ScanSchedule {
            event_debounce: config.scan_event_debounce,
            reconcile_interval: config.scan_reconcile_interval,
        },
    );
    let state = Arc::new(routes::AppState {
        pool: pool.clone(),
        music_dir: config.music_dir.clone(),
        scan_scheduler: scan_scheduler.clone(),
        mix_cache: Arc::new(mixes::MixCache::new()),
        daily_artists_cache: Arc::new(routes::DailyArtistsCache::new()),
        mix_weights: mix_weights.clone(),
        musicbrainz: Arc::new(musicbrainz::MusicBrainzService::production(pool.clone())),
        expected_authorities: Arc::from(config.expected_authorities.clone()),
    });

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", config.port))
        .await
        .with_context(|| format!("failed to listen on port {}", config.port))?;

    let server = async move {
        axum::serve(listener, routes::router(state))
            .with_graceful_shutdown(shutdown_signal())
            .await
    };
    tokio::pin!(server);

    let scanner_music_dir = config.music_dir.clone();
    let initialize_scanner = async move {
        // Start the fallback clock immediately, but install the watcher before
        // the initial scan so local events during that scan are not lost.
        let _periodic_reconciliation = scan_scheduler.spawn_periodic_reconciliation();
        let _library_watcher =
            scan_lifecycle::watch_library(&scanner_music_dir, scan_scheduler.clone())
                .await
                .context("failed to initialize the persistent Library watcher")?;
        scan_scheduler
            .request()
            .await
            .context("failed to start the initial Library scan")?;
        std::future::pending::<Result<()>>().await
    };

    tracing::info!(
        port = config.port,
        music_dir = %config.music_dir.display(),
        data_dir = %config.data_dir.display(),
        "my-buddy-matt is ready"
    );

    // Recursive watcher setup can be slow on large network Libraries. Poll it
    // alongside HTTP so startup remains browsable and health checks stay prompt.
    tokio::select! {
        result = &mut server => {
            result.context("HTTP server failed")?;
        }
        result = initialize_scanner => {
            result?;
        }
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
