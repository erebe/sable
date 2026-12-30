//! Hand a prepared sandbox to systemd. Only the worker runs Bubblewrap.

use super::{inherited_env, launch_plan::LaunchPlan, run};
use crate::{cli::Launch, command::systemd_service, store::Store, utils::account::RuntimeOwner};
use anyhow::{Context, Result, ensure};
use std::{env, ffi::OsString, fmt::Write, os::unix::ffi::OsStringExt, path::Path};

pub(in crate::command) fn start(store: &Store, args: Launch) -> Result<()> {
    // The picker needs the calling terminal. Surface validation errors here, not in
    // the journal. Only an attached launch can fall back to an interactive shell.
    let (sandbox, plan) = LaunchPlan::prepare_sandbox(store, &args)?;
    ensure!(
        !args.detach || !args.argv.is_empty() || plan.exec.is_some(),
        "--detach needs a program: name one after the sandbox, or set exec in its profile"
    );
    let program = env::current_exe().context("locating the sbl executable")?;
    let argv = service_args(store.root(), &args.name, args.runtime_owner, args.argv);
    // The worker must take its own lock; it will refuse a concurrent merge or launch.
    drop(sandbox);
    let variables = inherited_env::select(env::vars_os(), &plan.inherit_env);
    systemd_service::start(store, &args.name, args.detach, &program, &argv, variables)?;
    if args.detach {
        eprintln!(
            "Started {}. Follow its output with 'sbl logs {name} -f' and stop it with 'sbl stop {name}'",
            systemd_service::unit(&args.name),
            name = args.name,
        );
    }
    Ok(())
}

/// Reopen only: a concurrent removal must not create a new sandbox with a default profile.
pub(in crate::command) fn worker(store: Store, mut args: Launch) -> Result<()> {
    systemd_service::verify_worker(&store, &args.name)?;
    args.argv = args.argv.into_iter().map(decode).collect::<Result<_>>()?;
    let (sandbox, plan) = LaunchPlan::load_existing_sandbox(&store, &args)?;
    run::run(store, args, sandbox, plan)
}

fn service_args(
    store_root: &Path,
    name: &str,
    owner: Option<RuntimeOwner>,
    program: Vec<OsString>,
) -> Vec<OsString> {
    let mut argv = vec![
        "--sandbox-root".into(),
        store_root.into(),
        "__worker".into(),
    ];
    if let Some(RuntimeOwner { uid, gid }) = owner {
        argv.push(format!("--runtime-owner={uid}:{gid}").into());
    }
    argv.push(name.into());
    if !program.is_empty() {
        // Do not parse a program named like a subcommand or option as one.
        argv.push("--".into());
        argv.extend(program.into_iter().map(encode));
    }
    argv
}

// D-Bus strings must be UTF-8. Leave ordinary arguments readable in the unit,
// escaping only binary arguments and literal uses of our own prefix.
const BYTES: &str = "@sbl-bytes:";

fn encode(arg: OsString) -> OsString {
    if arg.to_str().is_some_and(|s| !s.starts_with(BYTES)) {
        return arg;
    }
    let mut text = String::from(BYTES);
    for byte in arg.into_vec() {
        write!(text, "{byte:02x}").expect("writing to a String cannot fail");
    }
    text.into()
}

fn decode(arg: OsString) -> Result<OsString> {
    let Some(hex) = arg.to_str().and_then(|s| s.strip_prefix(BYTES)) else {
        return Ok(arg);
    };
    ensure!(
        hex.is_ascii() && hex.len().is_multiple_of(2),
        "invalid worker argument"
    );
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .context("decoding worker argument")?;
    Ok(OsString::from_vec(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_reopens_the_sandbox_with_the_same_program() {
        let root = Path::new("/store");
        assert_eq!(
            service_args(root, "demo", None, vec!["rm".into(), "-p".into()]),
            [
                "--sandbox-root",
                "/store",
                "__worker",
                "demo",
                "--",
                "rm",
                "-p"
            ]
        );
        assert_eq!(
            service_args(root, "demo", None, Vec::new()),
            ["--sandbox-root", "/store", "__worker", "demo"]
        );
    }

    #[test]
    fn worker_arguments_round_trip_across_dbus() -> Result<()> {
        for original in [
            OsString::from_vec(vec![0xff, 0x7f]),
            "@sbl-bytes:ff".into(),
            "".into(),
            "$HOME".into(),
        ] {
            let encoded = encode(original.clone());
            assert!(encoded.to_str().is_some());
            assert_eq!(decode(encoded)?, original);
        }
        Ok(())
    }
}
