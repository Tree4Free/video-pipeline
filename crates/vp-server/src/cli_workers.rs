//! `vp-server worker ...`: manage hash workers from the command line.

use clap::Subcommand;
use vp_catalog::hash_workers::{self, HashWorker};
use vp_hasher::tokens;

use crate::app::App;

#[derive(Debug, Subcommand)]
pub enum WorkerCommand {
    /// Register a remote worker and print its token (shown only once).
    ///
    /// Without `--name` and `--max-concurrent` the worker supplies both when it first
    /// connects.
    Add {
        /// Stable id, e.g. `macmini`.
        id: String,
        /// Display name (default: from the worker, else the id).
        #[arg(long)]
        name: Option<String>,
        /// 0–100; new jobs go to the free worker with the highest weight.
        #[arg(long, default_value_t = 50)]
        weight: i64,
        /// Upper bound of parallel jobs (default: from the worker, else 2).
        #[arg(long)]
        max_concurrent: Option<i64>,
    },
    /// List workers.
    List,
    /// Change dispatch settings. The built-in worker has the id `local`.
    Set {
        id: String,
        #[arg(long)]
        enabled: Option<bool>,
        #[arg(long)]
        weight: Option<i64>,
        #[arg(long)]
        max_concurrent: Option<i64>,
        #[arg(long)]
        name: Option<String>,
    },
    /// Replace the token of a remote worker and print the new one.
    Token { id: String },
    /// Remove a remote worker.
    Remove { id: String },
}

fn print_worker(w: &HashWorker) {
    println!(
        "{:<16} {:<24} {:<8} weight {:>3}  max {:>2}  {}  last seen {}",
        w.id,
        w.name,
        if w.is_local { "local" } else { "remote" },
        w.weight,
        w.max_concurrent,
        if w.enabled { "enabled " } else { "disabled" },
        w.last_seen_at.as_deref().unwrap_or("never"),
    );
}

pub fn run(app: &App, cmd: WorkerCommand) -> anyhow::Result<()> {
    let db = &app.db;
    match cmd {
        WorkerCommand::Add {
            id,
            name,
            weight,
            max_concurrent,
        } => {
            let token = tokens::generate();
            let hash = tokens::hash(&token);
            let w = db.call_blocking(|c| {
                if name.is_none() && max_concurrent.is_none() {
                    hash_workers::insert_pending(c, &id, &hash, weight)
                } else {
                    let name = name.unwrap_or_else(|| id.clone());
                    hash_workers::insert_remote(
                        c,
                        &id,
                        &name,
                        &hash,
                        weight,
                        max_concurrent.unwrap_or(2),
                    )
                }
            })?;
            print_worker(&w);
            println!("\ntoken (store it now, it is not shown again):\n{token}");
        }
        WorkerCommand::List => {
            db.call_blocking(|c| {
                hash_workers::ensure_local(c, vp_hasher::local::DEFAULT_CONCURRENCY)
            })?;
            for w in db.call_blocking(|c| hash_workers::list(c))? {
                print_worker(&w);
            }
        }
        WorkerCommand::Set {
            id,
            enabled,
            weight,
            max_concurrent,
            name,
        } => {
            if id == hash_workers::LOCAL_WORKER_ID {
                db.call_blocking(|c| {
                    hash_workers::ensure_local(c, vp_hasher::local::DEFAULT_CONCURRENCY)
                })?;
            }
            let w = db.call_blocking(|c| {
                hash_workers::update_settings(
                    c,
                    &id,
                    enabled,
                    weight,
                    max_concurrent,
                    name.as_deref(),
                )
            })?;
            print_worker(&w);
        }
        WorkerCommand::Token { id } => {
            let token = tokens::generate();
            let hash = tokens::hash(&token);
            db.call_blocking(|c| hash_workers::set_token_hash(c, &id, &hash))?;
            println!("new token for {id} (the old one no longer works):\n{token}");
        }
        WorkerCommand::Remove { id } => {
            db.call_blocking(|c| hash_workers::remove(c, &id))?;
            println!("removed {id}");
        }
    }
    Ok(())
}
