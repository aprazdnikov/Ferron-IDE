use super::*;
use anyhow::{bail, ensure};
use futures::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use std::{
    env, thread,
    time::{Duration, Instant},
};

fn drain(mut pipe: impl AsyncRead + Unpin + Send + 'static, label: String) {
    thread::spawn(move || {
        futures_lite::future::block_on(async {
            let mut buffer = [0; 4096];
            let mut remaining = 8192;
            loop {
                match pipe.read(&mut buffer).await {
                    Ok(0) => break,
                    Ok(count) => {
                        let count = count.min(remaining);
                        if count > 0 {
                            eprintln!("{label}: {}", String::from_utf8_lossy(&buffer[..count]));
                            remaining -= count;
                        }
                    }
                    Err(error) => {
                        eprintln!("{label}: {error}");
                        break;
                    }
                }
            }
        });
    });
}

fn launch(directory: &Path, marker: &str) -> Result<ServerProcess> {
    let binary = LanguageServerBinary {
        path: env::var("FERRON_JAVA_PROXY")?.into(),
        arguments: vec![
            directory.into(),
            env::var("FERRON_PYTHON")?.into(),
            env::var("FERRON_JDTLS")?.into(),
            format!("--jvm-arg=-Dferron.instance={marker}").into(),
            "--jvm-arg=-Xms128m".into(),
            "-data".into(),
            directory.join("data").into(),
            "-configuration".into(),
            directory.join("config").into(),
        ],
        env: None,
    };
    let mut process =
        ServerProcess::spawn(&LanguageServerName("jdtls".into()), &binary, directory)?;
    let child = process.child_mut();
    drain(
        child.stdout.take().context("missing proxy stdout")?,
        format!("{marker} stdout"),
    );
    drain(
        child.stderr.take().context("missing proxy stderr")?,
        format!("{marker} stderr"),
    );
    let request = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"processId":null,"rootUri":null,"capabilities":{}}}"#;
    let message = format!("Content-Length: {}\r\n\r\n{request}", request.len());
    let stdin = process
        .child_mut()
        .stdin
        .as_mut()
        .context("missing proxy stdin")?;
    futures_lite::future::block_on(stdin.write_all(message.as_bytes()))?;
    Ok(process)
}

fn jvm(marker: &str) -> Result<Option<u32>> {
    let output =
        futures_lite::future::block_on(util::command::new_command("jps").arg("-lv").output())?;
    ensure!(
        output.status.success(),
        "jps failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let property = format!("-Dferron.instance={marker}");
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if line.contains("org.eclipse.equinox.launcher")
            && line.split_whitespace().any(|arg| arg == property)
        {
            return Ok(Some(
                line.split_whitespace()
                    .next()
                    .context("missing JVM PID")?
                    .parse()?,
            ));
        }
    }
    Ok(None)
}

fn await_start(process: &mut ServerProcess, marker: &str) -> Result<u32> {
    let start = Instant::now();
    loop {
        if let Some(status) = process.child_mut().try_status()? {
            bail!("proxy exited during startup: {status}");
        }
        if let Some(pid) = jvm(marker)? {
            return Ok(pid);
        }
        ensure!(
            start.elapsed() < Duration::from_secs(30),
            "JDT LS did not start for {marker}"
        );
        thread::sleep(Duration::from_millis(150));
    }
}

fn cleanup(process: ServerProcess, marker: &str, pid: u32) -> Result<()> {
    let start = Instant::now();
    drop(process);
    loop {
        let alive = jvm(marker)?.is_some();
        let elapsed = start.elapsed();
        ensure!(
            elapsed < Duration::from_secs(5),
            "JVM {pid} cleanup exceeded five seconds"
        );
        if !alive {
            println!("JDT LS PID {pid} disappeared from jps within {elapsed:?}");
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "requires the native Java proxy and JDT LS from ferron/tests/jdtls_native.py"]
fn cleanup_during_initialization() -> Result<()> {
    let first = util::test::TempTree::new(serde_json::json!({}));
    let second = util::test::TempTree::new(serde_json::json!({}));
    let old_marker = format!("old-{}", std::process::id());
    let new_marker = format!("new-{}", std::process::id());
    let mut old = launch(first.path(), &old_marker)?;
    let old_pid = await_start(&mut old, &old_marker)?;
    thread::sleep(Duration::from_secs(3));
    let status = old.child_mut().try_status()?;
    ensure!(
        status.is_none(),
        "old proxy exited before replacement: {status:?}"
    );
    let mut replacement = launch(second.path(), &new_marker)?;
    let new_pid = await_start(&mut replacement, &new_marker)?;
    let observed = jvm(&old_marker)?;
    ensure!(
        new_pid != old_pid && observed == Some(old_pid),
        "expected old JVM {old_pid} and new JVM {new_pid}, observed old JVM {observed:?}"
    );
    cleanup(old, &old_marker, old_pid)?;
    ensure!(
        jvm(&new_marker)? == Some(new_pid),
        "replacement JVM disappeared"
    );
    cleanup(replacement, &new_marker, new_pid)
}
