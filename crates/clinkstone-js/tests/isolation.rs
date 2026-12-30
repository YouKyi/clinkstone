#[cfg(not(all(target_os = "linux", not(target_arch = "arm"))))]
fn main() {}

#[cfg(all(target_os = "linux", not(target_arch = "arm")))]
#[path = "../src/jail.rs"]
mod jail;

#[cfg(all(target_os = "linux", not(target_arch = "arm")))]
fn main() -> std::io::Result<()> {
    clinkstone_js::run_if_child();
    probes::kernel()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(probes::scripts())
}

#[cfg(all(target_os = "linux", not(target_arch = "arm")))]
mod probes {
    use crate::jail;
    use clinkstone_js::evaluate;
    use std::{
        env,
        io::{self, ErrorKind},
        os::unix::process::ExitStatusExt,
        process::Command,
        time::{Duration, Instant},
    };

    // The engine has no such API. These probes check the kernel filter without it.
    pub fn kernel() -> io::Result<()> {
        if let Some(probe) = env::args().nth(1) {
            jail::install()?;
            match probe.as_str() {
                "--probe-file" => drop(std::fs::File::open("/dev/null")),
                "--probe-network" => drop(std::net::TcpListener::bind("127.0.0.1:0")),
                "--probe-process" => drop(Command::new("/bin/true").status()),
                "--probe-thread" => drop(std::thread::Builder::new().spawn(|| ())),
                _ => {}
            }
            std::process::exit(1);
        }
        for probe in [
            "--probe-file",
            "--probe-network",
            "--probe-process",
            "--probe-thread",
        ] {
            let status = Command::new(env::current_exe()?)
                .env_clear()
                .arg(probe)
                .status()?;
            assert_eq!(status.signal(), Some(libc::SIGSYS), "{probe}");
        }
        Ok(())
    }

    pub async fn scripts() -> io::Result<()> {
        assert_eq!(
            evaluate("globalThis.secret = 1; input", "été").await?,
            "été"
        );
        for (name, program) in [
            (
                "allocation",
                "let a=[]; while(true) a.push(new Uint8Array(1024*1024))",
            ),
            ("recursion", "function f(){return 1 + f()} f()"),
            ("file", "require('fs').readFileSync('/etc/passwd','utf8')"),
            ("import", "import('/etc/passwd').then(String)"),
            ("network", "fetch('https://localhost/')"),
            ("environment", "process.env.PATH"),
            ("output", "'a'.repeat(13 << 20)"),
            ("exception", "throw new Error(input)"),
            ("surrogate", "'\\ud800'"),
            ("number", "123"),
            ("undefined", "undefined"),
            ("syntax", "{"),
        ] {
            let start = Instant::now();
            let error = evaluate(program, "secret").await.expect_err(name);
            println!("{name} {:?}", start.elapsed());
            assert_eq!(error.kind(), ErrorKind::Other, "{name}");
            assert!(!error.to_string().contains("secret"));
        }
        assert_eq!(evaluate("typeof secret", "").await?, "undefined");
        assert!(evaluate("'ok'", &"x".repeat((12 << 20) + 1)).await.is_err());

        // An abandoned computation must not hold the only slot.
        let start = Instant::now();
        let endless = evaluate("for (;;) {}", "");
        assert!(
            tokio::time::timeout(Duration::from_secs(1), endless)
                .await
                .is_err()
        );
        assert_eq!(evaluate("'free'", "").await?, "free");
        assert!(start.elapsed() < Duration::from_secs(3));
        Ok(())
    }
}
