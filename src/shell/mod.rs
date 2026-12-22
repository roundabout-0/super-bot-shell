pub mod api;
pub mod config;
pub mod context;
pub mod gateway;
pub mod module;
pub mod notices;
pub mod registry;
pub mod rest;
pub mod services;
pub mod storage;

use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use self::api::ApiError;
use self::config::{ConfigError, ModuleEnv, ShellConfig};
use self::context::ShellHandle;
use self::gateway::GatewayRuntime;
use self::module::{ModuleError, ShellModule};
use self::notices::{NoticeBoard, NoticeLevel};
use self::registry::{BotRegistry, RegistryError};
use self::rest::RestPool;
use self::storage::{StorageError, StoragePools};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
const STORAGE_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum ShellError {
    Config(ConfigError),
    Registry(RegistryError),
    Storage(StorageError),
    Api(ApiError),
    ModuleManifest {
        module_id: &'static str,
        source: ModuleError,
    },
}

impl fmt::Display for ShellError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(err) => write!(f, "configuration error: {err}"),
            Self::Registry(err) => write!(f, "bot registry error: {err}"),
            Self::Storage(err) => write!(f, "storage error: {err}"),
            Self::Api(err) => write!(f, "API server error: {err}"),
            Self::ModuleManifest { module_id, source } => {
                write!(f, "module '{module_id}' manifest error: {source}")
            }
        }
    }
}

impl std::error::Error for ShellError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Config(err) => Some(err),
            Self::Registry(err) => Some(err),
            Self::Storage(err) => Some(err),
            Self::Api(err) => Some(err),
            Self::ModuleManifest { source, .. } => Some(source.as_ref()),
        }
    }
}

impl From<ConfigError> for ShellError {
    fn from(value: ConfigError) -> Self {
        Self::Config(value)
    }
}

impl From<RegistryError> for ShellError {
    fn from(value: RegistryError) -> Self {
        Self::Registry(value)
    }
}

impl From<StorageError> for ShellError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

impl From<ApiError> for ShellError {
    fn from(value: ApiError) -> Self {
        Self::Api(value)
    }
}

struct PreparedModule {
    folder_id: &'static str,
    module: Box<dyn ShellModule>,
    env: ModuleEnv,
}

pub async fn run(modules: Vec<(&'static str, Box<dyn ShellModule>)>) -> Result<(), ShellError> {
    let config = ShellConfig::from_env()?;
    let storage = StoragePools::init(&config).await?;

    let (registry, prepared) = match prepare_modules(modules, config.modules_dir.as_deref()) {
        Ok(res) => res,
        Err(err) => {
            close_storage_with_timeout(&storage).await;
            return Err(err);
        }
    };

    if prepared.is_empty() {
        tracing::warn!("No active modules discovered in src/modules/. Shell running idle.");
    } else {
        tracing::info!(
            module_count = prepared.len(),
            unique_bots = registry.bots().len(),
            declared_commands = registry.commands().len(),
            "Discovered modules and deduplicated bot configurations"
        );
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let notices = NoticeBoard::new();

    let rest = RestPool::from_registry(&registry, &config, &notices);
    let (gateway, raw_gateway_handles) = GatewayRuntime::start(
        &registry,
        &rest,
        &config,
        &notices,
        config.broadcast_capacity,
        shutdown_rx.clone(),
    )
    .await;
    let gateway_handles: Vec<JoinHandle<()>> = raw_gateway_handles
            .into_iter()
            .map(|inner| {
                let shard_notices = notices.clone();
                tokio::spawn(async move {
                    if let Err(err) = inner.await {
                        shard_notices.emit(
                            "shell::gateway",
                            NoticeLevel::Critical,
                            "Gateway Shard Task Panicked",
                            format!("A Discord gateway shard task panicked or aborted: {err}"),
                            "Inspect logs for panic details and restart the shell to recover the affected shard.",
                        );
                    }
                })
            })
            .collect();

    let shell = ShellHandle::new(
        rest,
        gateway.caches,
        gateway.senders,
        gateway.routing,
        gateway.statuses,
        gateway.event_tx,
        storage.clone(),
        shutdown_rx.clone(),
        Arc::new(registry.modules().to_vec()),
        Arc::new(registry.commands().to_vec()),
        notices.clone(),
        Arc::from(config.guild_name.as_str()),
    );

    let mut module_routes = Vec::new();
    for item in &prepared {
        if let Some(router) = item.module.routes(shell.clone(), item.env.clone()) {
            module_routes.push((item.folder_id, router));
        }
    }

    let api_handle = match api::start_api_server(
        &config,
        shell.clone(),
        module_routes,
        shutdown_rx.clone(),
    )
    .await
    {
        Ok(handle) => handle,
        Err(err) => {
            let _ = shutdown_tx.send(true);
            let drain = async {
                for handle in gateway_handles {
                    if let Err(join_err) = handle.await {
                        tracing::error!(error = %join_err, "Gateway shard task panicked during boot rollback");
                    }
                }
            };
            if tokio::time::timeout(SHUTDOWN_TIMEOUT, drain).await.is_err() {
                tracing::warn!("Timed out stopping gateway shards after API bind failure");
            }
            close_storage_with_timeout(&storage).await;
            return Err(err.into());
        }
    };

    let mut module_handles: Vec<JoinHandle<()>> = Vec::with_capacity(prepared.len());
    for item in prepared {
        let id = item.folder_id;
        let fut = item.module.start(shell.clone(), item.env);
        let mod_notices = notices.clone();
        let inner = tokio::spawn(async move {
            tracing::info!(module = id, "Module started");
            match fut.await {
                Ok(()) => tracing::info!(module = id, "Module stopped cleanly"),
                Err(err) => {
                    mod_notices.emit(
                        format!("module::{id}"),
                        NoticeLevel::Critical,
                        format!("Module '{id}' Exited With Error"),
                        format!("Module '{id}' failed during runtime: {err}"),
                        "Inspect logs and module .env; other modules and bots remain operational.",
                    );
                }
            }
        });
        let watch_notices = notices.clone();
        let handle = tokio::spawn(async move {
            if let Err(err) = inner.await {
                watch_notices.emit(
                    format!("module::{id}"),
                    NoticeLevel::Critical,
                    format!("Module '{id}' Task Panicked"),
                    format!("Module '{id}' panicked or aborted unexpectedly: {err}"),
                    "Inspect logs for panic details; other modules and bots remain operational.",
                );
            }
        });
        module_handles.push(handle);
    }

    wait_for_shutdown_signal().await;
    tracing::info!("Shutdown signal received; stopping modules, API, and Discord shards...");
    let _ = shutdown_tx.send(true);

    let shutdown_work = async {
        for handle in module_handles {
            if let Err(err) = handle.await {
                tracing::error!(error = %err, "Module task panicked during shutdown");
            }
        }
        for handle in gateway_handles {
            if let Err(err) = handle.await {
                tracing::error!(error = %err, "Gateway shard task panicked during shutdown");
            }
        }
        if let Some(handle) = api_handle {
            if let Err(err) = handle.await {
                tracing::error!(error = %err, "API server task panicked during shutdown");
            }
        }
    };

    if tokio::time::timeout(SHUTDOWN_TIMEOUT, shutdown_work)
        .await
        .is_err()
    {
        tracing::warn!(
            timeout_secs = SHUTDOWN_TIMEOUT.as_secs(),
            "Graceful shutdown timed out; forcing exit"
        );
    }

    close_storage_with_timeout(&storage).await;
    tracing::info!("Shell shutdown complete");
    Ok(())
}

async fn close_storage_with_timeout(storage: &StoragePools) {
    if tokio::time::timeout(STORAGE_CLOSE_TIMEOUT, storage.close())
        .await
        .is_err()
    {
        tracing::warn!(
            timeout_secs = STORAGE_CLOSE_TIMEOUT.as_secs(),
            "Timed out closing storage pools on shutdown; continuing exit"
        );
    }
}

fn prepare_modules(
    modules: Vec<(&'static str, Box<dyn ShellModule>)>,
    modules_dir: Option<&Path>,
) -> Result<(BotRegistry, Vec<PreparedModule>), ShellError> {
    let mut registry = BotRegistry::new();
    let mut prepared = Vec::with_capacity(modules.len());

    for (folder_id, module) in modules {
        let env = ModuleEnv::load_for_module(folder_id, modules_dir)?;
        let manifest = module
            .manifest(&env)
            .map_err(|source| ShellError::ModuleManifest {
                module_id: folder_id,
                source,
            })?;

        registry.register_manifest(folder_id, manifest)?;
        registry.register_commands(folder_id, module.commands())?;
        registry.register_slash_commands(module.slash_commands(&env))?;
        prepared.push(PreparedModule {
            folder_id,
            module,
            env,
        });
    }

    Ok((registry, prepared))
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    res = tokio::signal::ctrl_c() => {
                        if let Err(err) = res {
                            tracing::error!(error = %err, "Failed listening for SIGINT; awaiting SIGTERM");
                            let _ = sigterm.recv().await;
                        }
                    }
                    _ = sigterm.recv() => {}
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "Failed to install SIGTERM handler; falling back to SIGINT only");
                if let Err(ctrl_err) = tokio::signal::ctrl_c().await {
                    tracing::error!(error = %ctrl_err, "Failed listening for SIGINT; staying alive until killed");
                    std::future::pending::<()>().await;
                }
            }
        }
    }

    #[cfg(not(unix))]
    {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "Failed listening for Ctrl+C; staying alive until killed");
            std::future::pending::<()>().await;
        }
    }
}
