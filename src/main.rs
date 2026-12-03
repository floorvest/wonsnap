//! Wonsnap — tray-resident screenshot & freeform annotation tool.

mod app;
mod capture;
mod cloud;
mod config;
mod editor;
mod events;
mod gfx;
mod platform;
mod settings;

use std::time::Duration;

use anyhow::Result;
use tracing_subscriber::EnvFilter;
use winit::event_loop::{ControlFlow, EventLoop};

use crate::events::AppEvent;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("wonsnap=info")),
        )
        .init();

    // Dedicated background runtime for OAuth, HTTP uploads and file I/O. Its worker threads
    // are separate from the main thread, which belongs exclusively to winit.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("wonsnap-io")
        .enable_all()
        .build()?;

    let event_loop = EventLoop::<AppEvent>::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let mut app = app::App::new(event_loop.create_proxy(), runtime.handle().clone());
    event_loop.run_app(&mut app)?;

    drop(app);
    runtime.shutdown_timeout(Duration::from_secs(2));
    tracing::info!("bye");
    Ok(())
}
