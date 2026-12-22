//! `vp-server import`: imports the existing library folder into the catalog.

use clap::Args;
use vp_sorter::import::{ImportOptions, ImportReport, import_library};

use crate::app::App;

#[derive(Debug, Args)]
pub struct ImportArgs {
    /// Only report what would be imported; change nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// List every skipped file and every renamed name.
    #[arg(long, short)]
    pub verbose: bool,
}

pub async fn run(app: &App, args: ImportArgs) -> anyhow::Result<()> {
    let (analyzer, sorter) = app
        .db
        .call(|c| {
            Ok((
                vp_analyzer::settings::load(c)?,
                vp_sorter::settings::load(c)?,
            ))
        })
        .await?;
    let options = ImportOptions {
        dry_run: args.dry_run,
        extensions: analyzer.inbox.extensions.clone(),
    };
    // The server is usually not running in this process: store the events of the import
    // (the video timeline starts with "Imported …") while it runs.
    let mut events = app.bus.subscribe();
    let done = tokio_util::sync::CancellationToken::new();
    let db = app.db.clone();
    let extensions = app.extensions.clone();
    let finished = done.clone();
    let writer = tokio::spawn(async move {
        loop {
            let event = tokio::select! {
                biased;
                r = events.recv() => match r {
                    Ok(e) => e,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(skipped = n, "import events lost");
                        continue;
                    }
                    Err(_) => return,
                },
                () = finished.cancelled() => return,
            };
            let extensions = extensions.clone();
            if let Err(e) = db.call(move |c| extensions.store_event(c, &event)).await {
                tracing::warn!(error = %e, "storing an import event failed");
            }
        }
    });
    let report = import_library(&app.db, &app.bus, &app.storage, &sorter, &options).await;
    done.cancel();
    writer.await?;
    let report = report?;
    print_report(&report, &args);
    Ok(())
}

fn print_report(r: &ImportReport, args: &ImportArgs) {
    let verb = if args.dry_run {
        "would import"
    } else {
        "imported"
    };
    println!(
        "found {} video(s): {} with artist, {} unsorted, {} without artist",
        r.found, r.with_artist, r.unorganized, r.no_artist
    );
    println!(
        "{verb} {}, already in the catalog {}",
        r.imported, r.already_known
    );
    println!(
        "new artists: {}{}",
        r.new_artists.len(),
        if args.verbose && !r.new_artists.is_empty() {
            format!(
                " ({})",
                r.new_artists.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        } else {
            String::new()
        }
    );
    println!("other files left alone: {}", r.other_files);
    let renamed = if args.dry_run {
        "names to rename to NFC"
    } else {
        "names renamed to NFC"
    };
    println!("{renamed}: {}", r.renamed.len());
    if args.verbose {
        for (from, to) in &r.renamed {
            println!("  {from} -> {to}");
        }
    }
    println!("skipped: {}", r.skipped.len());
    let shown = if args.verbose { r.skipped.len() } else { 20 };
    for (path, reason) in r.skipped.iter().take(shown) {
        println!("  {path}: {reason}");
    }
    if r.skipped.len() > shown {
        println!("  … {} more (use --verbose)", r.skipped.len() - shown);
    }
    if !args.dry_run && r.imported > 0 {
        println!(
            "\nThe server probes, hashes and checks the imported videos in the background; \
             progress is on the dashboard."
        );
    }
}
