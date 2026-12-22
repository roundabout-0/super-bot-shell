mod shell;

use tracing_subscriber::EnvFilter;

fn main() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Load .env while single-threaded, before Tokio spawns worker threads.
    if let Err(err) = dotenvy::dotenv() {
        if !matches!(err, dotenvy::Error::Io(ref io) if io.kind() == std::io::ErrorKind::NotFound) {
            eprintln!(
                "WARN: failed to parse root .env: {}",
                shell::config::format_dotenv_error(&err)
            );
        }
    }

    let env_filter = match EnvFilter::try_from_default_env() {
        Ok(filter) => filter,
        Err(err) => {
            if std::env::var_os("RUST_LOG").is_some() {
                eprintln!("WARN: invalid RUST_LOG directive ({err}); falling back to default");
            }
            EnvFilter::new("info,twilight_gateway=info,sqlx=warn")
        }
    };

    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_target(true)
        .compact()
        .init();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            tracing::error!(error = %err, "Failed to build Tokio runtime");
            std::process::exit(1);
        }
    };

    let modules = discovered_modules();

    if let Err(err) = runtime.block_on(shell::run(modules)) {
        tracing::error!(error = %err, "Shell terminated with fatal error");
        std::process::exit(1);
    }
}

include!(concat!(env!("OUT_DIR"), "/generated_modules.rs"));
