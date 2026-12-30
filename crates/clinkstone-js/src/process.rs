use crate::{engine, jail};
use std::{
    env,
    io::{self, Read, Write},
    process::Stdio,
    sync::LazyLock,
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
    time::timeout,
};

const CHILD: &str = "--js-sandbox";
const SHARED: &str = "--shared";
const MAX_PROGRAM: usize = 256 << 10;
const MAX_INPUT: usize = 12 << 20;
pub(crate) const MAX_OUTPUT: usize = 12 << 20;
pub(crate) const LIMIT: Duration = Duration::from_secs(45);
const ISOLATION: i32 = 2;
static SLOT: Semaphore = Semaphore::const_new(1);

// With a single processor, the child must leave it to the audio regularly. The answer includes
// the container's quota, whose files are no longer readable once the server is confined.
static SINGLE: LazyLock<bool> =
    LazyLock::new(|| thread::available_parallelism().is_ok_and(|n| n.get() == 1));

fn failed() -> io::Error {
    io::Error::other("Isolated JavaScript computation failed")
}

/// The program receives a global string `input` and must return a string.
/// `Unsupported` means that the isolation is missing: nothing was executed.
/// The program, the data and the engine's errors never reach the logs.
pub async fn evaluate(program: &str, input: &str) -> io::Result<String> {
    if program.len() > MAX_PROGRAM || input.len() > MAX_INPUT {
        return Err(failed());
    }
    let _slot = SLOT.acquire().await.map_err(|_| failed())?;
    let mut child = Command::new(env::current_exe()?)
        .arg(CHILD)
        .args(SINGLE.then_some(SHARED))
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or_else(failed)?;
    let stdout = child.stdout.take().ok_or_else(failed)?;
    let result = timeout(LIMIT, async {
        // A child without isolation exits before reading: its status says more than the broken pipe.
        let sent = async {
            stdin.write_u32(program.len() as u32).await?;
            stdin.write_all(program.as_bytes()).await?;
            stdin.write_all(input.as_bytes()).await
        }
        .await;
        drop(stdin);
        let mut out = Vec::new();
        stdout
            .take(MAX_OUTPUT as u64 + 1)
            .read_to_end(&mut out)
            .await?;
        if out.len() > MAX_OUTPUT {
            return Err(failed());
        }
        let status = child.wait().await?;
        if status.code() == Some(ISOLATION) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        sent?;
        if !status.success() {
            return Err(failed());
        }
        String::from_utf8(out).map_err(|_| failed())
    })
    .await
    .unwrap_or_else(|_| Err(failed()));
    if result.is_err() {
        let _ = timeout(Duration::from_millis(100), child.kill()).await;
    }
    result
}

/// The engine alone, without any process or limit from the kernel. Only for tests on known scripts.
pub fn compute(program: &str, input: String) -> Option<String> {
    engine::run(program, input, false)
}

pub fn run_if_child() {
    LazyLock::force(&SINGLE);
    if env::args_os().nth(1).is_some_and(|s| s == CHILD) {
        std::process::exit(child());
    }
}

fn child() -> i32 {
    if jail::install().is_err() {
        return ISOLATION;
    }
    let shared = env::args_os().nth(2).is_some_and(|s| s == SHARED);
    let result = receive()
        .ok()
        .and_then(|(program, input)| engine::run(&program, input, shared))
        .and_then(|out| {
            let mut stdout = io::stdout().lock();
            stdout.write_all(out.as_bytes()).ok()?;
            stdout.flush().ok()
        });
    i32::from(result.is_none())
}

fn receive() -> io::Result<(String, String)> {
    let mut stdin = io::stdin().lock();
    let mut header = [0; 4];
    stdin.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_PROGRAM {
        return Err(failed());
    }
    let mut program = vec![0; len];
    stdin.read_exact(&mut program)?;
    let mut input = String::new();
    stdin
        .take(MAX_INPUT as u64 + 1)
        .read_to_string(&mut input)?;
    if input.len() > MAX_INPUT {
        return Err(failed());
    }
    Ok((String::from_utf8(program).map_err(|_| failed())?, input))
}
