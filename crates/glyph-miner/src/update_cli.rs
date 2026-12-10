//! `glyph-miner update` command: release checks, install, and rollback.
//!
//! Argument parsing mirrors the TypeScript updater so the exit codes, error
//! codes, and output stay stable for scripts and installer tests.

use std::cmp::Ordering;
use std::path::PathBuf;

use update::{
    Channel, CheckOptions, PerformOptions, UpdateResult, check_for_update, perform_update,
    resolve_install_path, resolve_manifest_url,
};

use crate::{CliError, VERSION, environment, home_dir};

const SECRET_FLAG_PREFIXES: [&str; 4] = ["--password", "--token", "--secret", "--bearer"];

#[derive(Debug, Default)]
struct Options {
    channel: Option<String>,
    config_path: Option<PathBuf>,
    check: bool,
    allow_downgrade: bool,
    rollback: bool,
    help: bool,
    version: bool,
}

fn missing_value(name: &str) -> CliError {
    CliError::coded("update.missing_value", format!("{name} requires a value"))
}

fn parse(args: &[String]) -> Result<Options, CliError> {
    let mut options = Options::default();
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        if SECRET_FLAG_PREFIXES
            .iter()
            .any(|prefix| argument.starts_with(prefix))
        {
            return Err(CliError::coded(
                "update.secret_on_cli",
                format!("secrets are not accepted on the command line: {argument}"),
            ));
        }
        if !argument.starts_with("--") {
            return Err(CliError::coded(
                "update.unknown_argument",
                format!("unexpected argument: {argument}"),
            ));
        }

        let (name, inline_value) = match argument.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (argument.as_str(), None),
        };
        let mut take_value = |name: &str| -> Result<String, CliError> {
            if let Some(value) = inline_value {
                if value.is_empty() {
                    return Err(missing_value(name));
                }
                return Ok(value.to_owned());
            }
            let next = args
                .get(index + 1)
                .filter(|next| !next.starts_with("--"))
                .ok_or_else(|| missing_value(name))?;
            index += 1;
            Ok(next.clone())
        };
        let reject_value = |name: &str| -> Result<(), CliError> {
            match inline_value {
                None => Ok(()),
                Some("") => Err(CliError::coded(
                    "update.unexpected_value",
                    format!("{name} does not take a value"),
                )),
                Some(value) => Err(CliError::coded(
                    "update.unexpected_value",
                    format!("{name} does not take a value: {value}"),
                )),
            }
        };

        match name {
            "--channel" => {
                let value = take_value(name)?;
                if !update::is_channel(&value) {
                    return Err(CliError::coded(
                        "update.invalid_channel",
                        format!("unknown channel: {value} (use stable, beta, or nightly)"),
                    ));
                }
                options.channel = Some(value);
            }
            "--config" => options.config_path = Some(PathBuf::from(take_value(name)?)),
            "--check" => {
                reject_value(name)?;
                options.check = true;
            }
            "--allow-downgrade" => {
                reject_value(name)?;
                options.allow_downgrade = true;
            }
            "--rollback" => {
                reject_value(name)?;
                options.rollback = true;
            }
            "--help" => {
                reject_value(name)?;
                options.help = true;
            }
            "--version" => {
                reject_value(name)?;
                options.version = true;
            }
            other => {
                return Err(CliError::coded(
                    "update.unknown_flag",
                    format!("unknown flag: {other}"),
                ));
            }
        }
        index += 1;
    }
    Ok(options)
}

pub fn help() -> String {
    [
        "glyph-miner update [options]",
        "",
        "  --channel <name>     stable | beta | nightly (default: config channel)",
        "  --check              Check for an update without downloading",
        "  --allow-downgrade    Allow installing an older release",
        "  --rollback           Restore the binary and scorer library from the previous update",
        "  --config <path>      Config TOML path (default: XDG config path)",
        "  --help               Print usage and exit",
        "  --version            Print installed version and exit",
        "",
        "The update verifies both the miner binary and the scorer library SHA-256",
        "and installs them together atomically. Set GLYPH_MINER_MANIFEST_URL to use",
        "a hosted manifest instead of GitHub Releases.",
    ]
    .join("\n")
}

pub fn run(args: &[String]) -> Result<i32, CliError> {
    let options = parse(args)?;
    if options.help {
        println!("{}", help());
        return Ok(0);
    }
    if options.version {
        println!("glyph-miner {VERSION}");
        return Ok(0);
    }

    let env = environment();
    let exec_path = std::env::current_exe().map_err(|error| {
        CliError::coded(
            "update.install_path_unknown",
            format!("cannot resolve the running executable: {error}"),
        )
    })?;

    if options.rollback {
        let install_path = resolve_install_path(&env, &exec_path).map_err(update_error)?;
        let mut perform = PerformOptions::new("", Channel::Stable, VERSION, install_path);
        perform.rollback = true;
        match block_on(perform_update(perform))?.map_err(update_error)? {
            UpdateResult::RolledBack {
                install_path,
                library_path,
                binary_mode,
                library_mode,
            } => {
                println!("rolled back {}", install_path.display());
                println!(
                    "installed {} (mode {:04o})",
                    install_path.display(),
                    binary_mode
                );
                println!(
                    "installed {} (mode {:04o})",
                    library_path.display(),
                    library_mode
                );
                return Ok(0);
            }
            _ => {
                return Err(CliError::coded(
                    "update.rollback_failed",
                    "rollback did not restore the pair",
                ));
            }
        }
    }

    let home = home_dir()?;
    let loaded = load_config(&options, &env, home)?;
    let channel = match &options.channel {
        Some(value) => Channel::parse(value).ok_or_else(|| {
            CliError::coded(
                "update.invalid_channel",
                format!("unknown channel: {value} (use stable, beta, or nightly)"),
            )
        })?,
        None => Channel::parse(&loaded.config.channel).ok_or_else(|| {
            CliError::coded(
                "update.invalid_channel",
                format!(
                    "unknown channel: {} (use stable, beta, or nightly)",
                    loaded.config.channel
                ),
            )
        })?,
    };
    let manifest_url = resolve_manifest_url(&env, channel).map_err(update_error)?;
    let check_options = CheckOptions::new(manifest_url, channel, VERSION);

    if options.check {
        let check = block_on(check_for_update(&check_options))?.map_err(update_error)?;
        match check.comparison {
            Ordering::Greater => {
                println!(
                    "update available: {} -> {} ({}, {})",
                    check.current_version, check.release.version, channel, check.platform.key
                );
                println!("run glyph-miner update to install it");
            }
            Ordering::Less => {
                println!(
                    "installed {} is newer than {} {}; use --allow-downgrade to install it",
                    check.current_version, channel, check.release.version
                );
            }
            Ordering::Equal => {
                println!(
                    "glyph-miner {} is up to date ({})",
                    check.current_version, channel
                );
            }
        }
        return Ok(0);
    }

    let install_path = resolve_install_path(&env, &exec_path).map_err(update_error)?;
    let mut perform = PerformOptions::new("", channel, VERSION, install_path);
    perform.manifest_url = check_options.manifest_url;
    perform.allow_downgrade = options.allow_downgrade;
    let result = block_on(perform_update(perform))?.map_err(update_error)?;
    match result {
        UpdateResult::UpToDate { check } => {
            println!(
                "glyph-miner {} is up to date ({})",
                check.current_version, channel
            );
        }
        UpdateResult::WouldUpdate {
            check,
            install_path,
        } => {
            println!(
                "would update {} -> {} ({})",
                check.current_version,
                check.release.version,
                install_path.display()
            );
        }
        UpdateResult::Updated {
            check,
            install_path,
            library_path,
            previous_version,
            binary_mode,
            library_mode,
        } => {
            println!(
                "updated glyph-miner {} -> {} ({})",
                previous_version, check.release.version, channel
            );
            println!(
                "installed {} (mode {:04o})",
                install_path.display(),
                binary_mode
            );
            println!(
                "installed {} (mode {:04o})",
                library_path.display(),
                library_mode
            );
        }
        UpdateResult::RolledBack { .. } => {
            return Err(CliError::coded(
                "update.rollback_failed",
                "rollback did not restore the pair",
            ));
        }
    }
    Ok(0)
}

fn load_config(
    options: &Options,
    env: &std::collections::HashMap<String, String>,
    home: PathBuf,
) -> Result<config::Loaded, CliError> {
    let mut args = Vec::new();
    if let Some(path) = &options.config_path {
        args.push("--config".to_owned());
        args.push(path.to_string_lossy().into_owned());
    }
    if let Some(channel) = &options.channel {
        args.push("--channel".to_owned());
        args.push(channel.clone());
    }
    config::load(&args, env, home).map_err(|error| CliError::coded(error.code, error.message))
}

fn update_error(error: update::UpdateError) -> CliError {
    CliError::coded(error.code().to_owned(), error.message().to_owned())
}

fn block_on<F: Future>(future: F) -> Result<F::Output, CliError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            CliError::coded(
                "update.runtime_failed",
                format!("cannot start the update runtime: {error}"),
            )
        })?;
    Ok(runtime.block_on(future))
}
