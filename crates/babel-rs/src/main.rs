use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use babel_router::{BabelRouter, RouteExporter, RouteSnapshot, RouterHandle};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Notify, RwLock, mpsc, watch};
use tokio::task::JoinSet;
use tracing::{info, warn};

mod config;
mod control;
mod interfaces;
mod linux;
mod origins;
mod ownership;
mod policy;
mod rotating_log;
mod shutdown;
mod state;

use config::Config;
use control::{DaemonCommand, ReloadResult, RuntimeMetadata};
use linux::LinuxExporter;

const DEFAULT_CONTROL_SOCKET: &str = "/run/babel-rs/babel-rs.ctl";

#[derive(Parser)]
#[command(version, about)]
struct Args {
    #[command(subcommand)]
    command: Option<CliCommand>,

    // Compatibility with the v0.1 daemon invocation.
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    control_socket: Option<PathBuf>,
}

#[derive(Subcommand)]
enum CliCommand {
    Run {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        control_socket: Option<PathBuf>,
        /// Write daemon logs here, keeping the current and previous 1 MiB files.
        #[arg(long, env = "BABEL_RS_LOG_FILE")]
        log_file: Option<PathBuf>,
    },
    Check {
        #[arg(long)]
        config: PathBuf,
    },
    Status {
        #[arg(long, default_value = DEFAULT_CONTROL_SOCKET)]
        socket: PathBuf,
    },
    Interfaces {
        #[arg(long, default_value = DEFAULT_CONTROL_SOCKET)]
        socket: PathBuf,
    },
    Neighbors {
        #[arg(long, default_value = DEFAULT_CONTROL_SOCKET)]
        socket: PathBuf,
    },
    Routes {
        #[arg(long, default_value = DEFAULT_CONTROL_SOCKET)]
        socket: PathBuf,
        #[arg(long)]
        destination: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        interface: Option<String>,
    },
    Reload {
        #[arg(long, default_value = DEFAULT_CONTROL_SOCKET)]
        socket: PathBuf,
    },
    Shutdown {
        #[arg(long, default_value = DEFAULT_CONTROL_SOCKET)]
        socket: PathBuf,
    },
}

enum Mode {
    Run {
        config: PathBuf,
        control_socket: Option<PathBuf>,
        log_file: Option<PathBuf>,
    },
    Check(PathBuf),
    Request {
        socket: PathBuf,
        command: &'static str,
        params: Value,
    },
}

enum ServiceExit {
    Interfaces(Result<(), interfaces::InterfaceManagerError>),
    Exporter,
    Control(Result<(), control::ControlError>),
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mode = mode(Args::parse())?;
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env());
    if let Mode::Run {
        log_file: Some(path),
        ..
    } = &mode
    {
        let writer = rotating_log::RotatingLog::new(path);
        subscriber
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(writer))
            .init();
    } else {
        subscriber.init();
    }
    match mode {
        Mode::Run {
            config,
            control_socket,
            log_file,
        } => {
            let result = run_daemon(config, control_socket).await;
            if log_file.is_some()
                && let Err(error) = &result
            {
                tracing::error!(%error, "Babel daemon stopped");
            }
            result
        }
        Mode::Check(path) => {
            Config::load(&path)?;
            Ok(())
        }
        Mode::Request {
            socket,
            command,
            params,
        } => {
            let value = control::request(&socket, command, params).await?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }
    }
}

fn mode(args: Args) -> Result<Mode, Box<dyn std::error::Error>> {
    let value = match args.command {
        Some(CliCommand::Run {
            config,
            control_socket,
            log_file,
        }) => Mode::Run {
            config,
            log_file,
            control_socket: Some(
                control_socket.unwrap_or_else(|| PathBuf::from(DEFAULT_CONTROL_SOCKET)),
            ),
        },
        Some(CliCommand::Check { config }) => Mode::Check(config),
        Some(CliCommand::Status { socket }) => request_mode(socket, "status", json!({})),
        Some(CliCommand::Interfaces { socket }) => request_mode(socket, "interfaces", json!({})),
        Some(CliCommand::Neighbors { socket }) => request_mode(socket, "neighbors", json!({})),
        Some(CliCommand::Routes {
            socket,
            destination,
            source,
            interface,
        }) => request_mode(
            socket,
            "routes",
            json!({"destination": destination, "source": source, "interface": interface}),
        ),
        Some(CliCommand::Reload { socket }) => request_mode(socket, "reload", json!({})),
        Some(CliCommand::Shutdown { socket }) => request_mode(socket, "shutdown", json!({})),
        None => Mode::Run {
            config: args.config.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "use `babel-rs run --config PATH` or `babel-rs --config PATH`",
                )
            })?,
            control_socket: args.control_socket,
            log_file: None,
        },
    };
    Ok(value)
}

fn request_mode(socket: PathBuf, command: &'static str, params: Value) -> Mode {
    Mode::Request {
        socket,
        command,
        params,
    }
}

async fn run_daemon(
    config_path: PathBuf,
    control_socket: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut active_config, digest) = load_config(&config_path)?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let protocol_ownership = Arc::new(ownership::ProtocolOwnership::acquire(
        active_config.export.protocol,
    )?);
    let state = state::load_or_create(
        active_config.router_id.as_deref(),
        PathBuf::from(&active_config.state_file).as_path(),
        Some(Arc::clone(&protocol_ownership)),
    )?;
    let exporter = LinuxExporter::new(
        active_config.export.clone(),
        Arc::clone(&protocol_ownership),
    )?;
    tokio::select! {
        biased;
        _ = interrupt.recv() => return Ok(()),
        _ = terminate.recv() => return Ok(()),
        result = tokio::time::timeout(
            Duration::from_millis(u64::from(active_config.shutdown_timeout_ms)),
            exporter.begin_recovery(&active_config),
        ) => result.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "startup FIB recovery timed out"))??,
    }
    let mut builder = BabelRouter::builder()
        .router_id(state.router_id)
        .sequence_number(state.sequence_number)
        .sequence_store(state.store)
        .route_selection(active_config.route_selection.into())
        .limits(active_config.limits.effective())
        .exporter(exporter.clone())
        .route_policy(Arc::new(policy::DaemonPolicy::new(&active_config)));
    for (key, metric) in origins::snapshot(&active_config).await? {
        builder = builder.originate(key, metric);
    }
    let router = builder
        .shutdown_timeout(std::time::Duration::from_millis(u64::from(
            active_config.shutdown_timeout_ms,
        )))
        .start()
        .await?;
    let handle = router.handle();
    let router_abort = router.abort_handle();
    let mut running = Box::pin(router.wait());

    let metadata = Arc::new(RwLock::new(RuntimeMetadata {
        shutdown_timeout_ms: active_config.shutdown_timeout_ms,
        config_generation: 1,
        active_config_sha256: digest,
        last_reload_error: None,
    }));
    let (config_tx, config_rx) = watch::channel(active_config.clone());
    let (services_shutdown, shutdown_rx) = watch::channel(false);
    let (command_tx, mut command_rx) = mpsc::channel(16);
    let control_enabled = control_socket.is_some();
    let _command_keepalive = command_tx.clone();
    let mut services = JoinSet::new();
    let origin_refresh = Arc::new(Notify::new());
    {
        let handle = handle.clone();
        let shutdown = shutdown_rx.clone();
        let refresh = Arc::clone(&origin_refresh);
        services.spawn(async move {
            ServiceExit::Interfaces(interfaces::run(handle, config_rx, refresh, shutdown).await)
        });
    }
    {
        let exporter = exporter.clone();
        let shutdown = shutdown_rx.clone();
        services.spawn(async move {
            exporter.run_reconciler(shutdown).await;
            ServiceExit::Exporter
        });
    }
    if let Some(path) = control_socket {
        let shared = control::Shared {
            started: Instant::now(),
            metadata: Arc::clone(&metadata),
            router: handle.clone(),
            exporter: exporter.clone(),
        };
        let shutdown = shutdown_rx.clone();
        services.spawn(async move {
            ServiceExit::Control(control::serve(path, shared, command_tx, shutdown).await)
        });
    }

    let mut router_finished = false;
    // The signal select surrounds the whole event loop, so a reload waiting
    // for a router/exporter operation cannot postpone a requested shutdown.
    let event_loop = async {
        let run_result: Result<(), Box<dyn std::error::Error>> = loop {
            tokio::select! {
                result = &mut running => {
                    router_finished = true;
                    break result.map_err(|error| Box::new(error) as _);
                },
                // Coalesce link/address events and serialize snapshots with reloads.
                _ = origin_refresh.notified() => {
                    match origins::snapshot(&active_config).await {
                        Ok(origins) => {
                            if let Err(error) = handle.replace_origins(origins).await {
                                break Err(Box::new(error) as _);
                            }
                        }
                        Err(error) => warn!(%error, "address redistribution failed; retrying"),
                    }
                }
                value = hangup.recv() => {
                    if value.is_none() {
                        break Err(Box::new(io::Error::new(io::ErrorKind::BrokenPipe, "SIGHUP signal stream ended")) as _);
                    }
                    if let Err(error) = reload_and_record(
                        &config_path,
                        &mut active_config,
                        &handle,
                        &config_tx,
                        &exporter,
                        &metadata,
                    ).await {
                        warn!(%error, "configuration reload rejected; old configuration remains active");
                    }
                }
                command = command_rx.recv(), if control_enabled => match command {
                    Some(DaemonCommand::Reload { reply }) => {
                        let result = reload_and_record(
                            &config_path,
                            &mut active_config,
                            &handle,
                            &config_tx,
                            &exporter,
                            &metadata,
                        ).await.map_err(|error| error.to_string());
                        let _ = reply.send(result);
                    }
                    Some(DaemonCommand::Shutdown { accepted, response_flushed }) => {
                        let _ = accepted.send(());
                        return (Ok(()), Some(response_flushed));
                    }
                    None => break Err(Box::new(io::Error::new(io::ErrorKind::BrokenPipe, "control command channel closed")) as _),
                },
                service = services.join_next(), if !services.is_empty() => {
                    let message = match service {
                        Some(Ok(ServiceExit::Interfaces(Ok(())))) => "interface manager stopped unexpectedly".into(),
                        Some(Ok(ServiceExit::Interfaces(Err(error)))) => format!("interface manager failed: {error}"),
                        Some(Ok(ServiceExit::Exporter)) => "route exporter reconciler stopped unexpectedly".into(),
                        Some(Ok(ServiceExit::Control(Ok(())))) => "control server stopped unexpectedly".into(),
                        Some(Ok(ServiceExit::Control(Err(error)))) => format!("control server failed: {error}"),
                        Some(Err(error)) => format!("critical task panicked: {error}"),
                        None => "all critical tasks stopped unexpectedly".into(),
                    };
                    break Err(Box::new(io::Error::other(message)) as _);
                }
            }
        };
        (run_result, None)
    };
    let (mut run_result, response_flushed) = tokio::select! {
        biased;
        _ = interrupt.recv() => (Ok(()), None),
        _ = terminate.recv() => (Ok(()), None),
        result = event_loop => result,
    };

    let retain =
        run_result.is_err() || active_config.shutdown_policy == config::ShutdownPolicy::Retain;
    let deadline = shutdown::Deadline::new(active_config.shutdown_timeout_ms);
    if let Err(error) = &run_result {
        warn!(%error, "daemon stopping after failure");
    }
    let cleanup: Result<(), shutdown::TimedOut> = async {
        let _ = services_shutdown.send(true);
        if retain {
            handle.request_restart();
        } else {
            handle.shutdown();
        }
        if let Some(response_flushed) = response_flushed {
            let _ = deadline
                .wait(
                    "control response flush",
                    tokio::time::timeout(Duration::from_secs(1), response_flushed),
                )
                .await?;
        }
        if !router_finished
            && let Err(error) = deadline
                .wait(
                    "router cleanup (retractions, checkpoint, routes/rules)",
                    &mut running,
                )
                .await?
        {
            warn!(%error, "router failed during shutdown; attempting route export cleanup");
            router_finished = true;
            if run_result.is_ok() {
                run_result = Err(Box::new(error));
            }
        }
        // If the engine failed before its orderly shutdown path, still try to
        // Apply the chosen FIB policy using the remainder of the same deadline.
        if router_finished
            && let Err(error) = deadline
                .wait("route export cleanup after router exit", async {
                    if retain {
                        exporter.retain().await
                    } else {
                        exporter.shutdown(RouteSnapshot::default()).await
                    }
                })
                .await?
        {
            warn!(%error, "final route export cleanup failed");
            if run_result.is_ok() {
                run_result = Err(io::Error::other(error.to_string()).into());
            }
        }
        deadline
            .wait("background task completion", async {
                while let Some(result) = services.join_next().await {
                    if let Err(error) = result {
                        warn!(%error, "critical task join failed during shutdown");
                    }
                }
            })
            .await?;
        Ok(())
    }
    .await;
    if let Err(error) = cleanup {
        warn!(
            phase = error.phase,
            timeout_ms = error.timeout_ms,
            "shutdown deadline exceeded; cleanup may be incomplete"
        );
        let _ = services_shutdown.send(true);
        if retain {
            handle.request_restart();
        } else {
            handle.shutdown();
        }
        router_abort.abort();
        services.abort_all();
        return Err(Box::new(error));
    }
    run_result
}

async fn reload_and_record(
    path: &Path,
    active: &mut Config,
    router: &RouterHandle,
    config_tx: &watch::Sender<Config>,
    exporter: &LinuxExporter,
    metadata: &Arc<RwLock<RuntimeMetadata>>,
) -> Result<ReloadResult, Box<dyn std::error::Error>> {
    match reload(path, active, router, config_tx, exporter).await {
        Ok(digest) => {
            let mut state = metadata.write().await;
            state.shutdown_timeout_ms = active.shutdown_timeout_ms;
            state.config_generation = state.config_generation.wrapping_add(1);
            state.active_config_sha256 = digest.clone();
            state.last_reload_error = None;
            info!(
                generation = state.config_generation,
                "configuration reload committed"
            );
            Ok(ReloadResult {
                config_generation: state.config_generation,
                active_config_sha256: digest,
            })
        }
        Err(error) => {
            metadata.write().await.last_reload_error = Some(error.to_string());
            Err(error)
        }
    }
}

async fn reload(
    path: &Path,
    active: &mut Config,
    router: &RouterHandle,
    config_tx: &watch::Sender<Config>,
    exporter: &LinuxExporter,
) -> Result<String, Box<dyn std::error::Error>> {
    let (candidate, digest) = load_config(path)?;
    if !active.reload_identity_matches(&candidate) {
        return Err(Box::new(io::Error::new(
            io::ErrorKind::InvalidInput,
            "router_id, state_file, restart_recovery_seconds, route_selection, limits, and export.protocol cannot change during reload",
        )));
    }

    let new_origins = origins::snapshot(&candidate).await?;
    exporter.recovery_interfaces(&candidate).await?;
    router
        .set_shutdown_timeout(std::time::Duration::from_millis(u64::from(
            candidate.shutdown_timeout_ms,
        )))
        .await?;
    // Commit the protocol-owned origins in one serialized engine event.  No
    // observer sees the candidate configuration before all validation has
    // completed, and removed origins share one sequence transition.
    router.replace_origins(new_origins).await?;
    if active.export != candidate.export || active.policy != candidate.policy {
        router
            .replace_route_policy(Arc::new(policy::DaemonPolicy::new(&candidate)))
            .await?;
    }
    if active.export != candidate.export || active.policy.import != candidate.policy.import {
        exporter.update_export(candidate.export.clone()).await;
    }
    config_tx
        .send(candidate.clone())
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "interface manager stopped"))?;
    *active = candidate;
    Ok(digest)
}

fn load_config(path: &Path) -> Result<(Config, String), Box<dyn std::error::Error>> {
    let contents = std::fs::read_to_string(path)?;
    let digest = Sha256::digest(contents.as_bytes());
    Ok((Config::parse(&contents)?, format!("{digest:x}")))
}
