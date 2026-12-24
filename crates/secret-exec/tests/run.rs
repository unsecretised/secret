//! The same expectations for both places, and escape attempts for the sandbox.
//! Those are skipped where `container` is not set up, such as in CI.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use secret_exec::{
    ExecError, Exit, Host, Io, Job, Limits, SDK, Sandboxes, Services, excerpt, page,
};
use tokio::sync::watch;
use uuid::Uuid;

struct Echo;

impl Services for Echo {
    fn call(
        &self,
        tool: String,
        arguments: String,
    ) -> std::pin::Pin<Box<dyn Future<Output = (bool, String)> + Send + '_>> {
        Box::pin(async move { (tool != "forbidden", format!("{tool} {arguments}")) })
    }
}

enum Place {
    Host(Host),
    Sandbox(Sandboxes, Uuid, Limits),
}

const IMAGE: &str = "docker.io/library/python:3.14-slim-trixie";

fn limits() -> Limits {
    Limits {
        image: IMAGE.into(),
        memory_mb: 512,
        cpus: 2,
        processes: 128,
        disk_gb: 1,
    }
}

impl Place {
    /// `None`, and says so, if this machine has no sandboxes.
    async fn sandbox() -> Option<Place> {
        if let Err(error) = Sandboxes::check(IMAGE).await {
            eprintln!("SKIPPED sandbox tests: {error}");
            assert!(
                std::env::var_os("SECRET_TEST_SANDBOX").is_none(),
                "sandbox required"
            );
            return None;
        }
        let id = Uuid::new_v4();
        Some(Place::Sandbox(
            Sandboxes::new(&id.to_string()),
            id,
            limits(),
        ))
    }

    async fn go(
        &self,
        job: Job,
        stop: watch::Receiver<bool>,
        limit: u64,
    ) -> (Result<Exit, ExecError>, String) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("out");
        let io = Io {
            services: Arc::new(Echo),
            output: &path,
            limit,
            stop,
            talk: None,
        };
        let exit = match self {
            Place::Host(h) => h.run(&job, io).await,
            Place::Sandbox(s, id, limits) => s.run(*id, limits, &job, io).await,
        };
        let text = std::fs::read(&path).unwrap_or_default();
        (exit, String::from_utf8_lossy(&text).into_owned())
    }

    async fn sh(&self, command: &str) -> (Exit, String) {
        let (_keep, stop) = watch::channel(false);
        let (exit, text) = self.go(job(command), stop, 1 << 20).await;
        (exit.unwrap(), text)
    }

    async fn python(&self, code: &str) -> (Exit, String) {
        let mut job = job("python3 $SECRET_FILES/main.py");
        job.files.insert("main.py".into(), code.into());
        let (_keep, stop) = watch::channel(false);
        let (exit, text) = self.go(job, stop, 1 << 20).await;
        (exit.unwrap(), text)
    }
}

fn job(command: &str) -> Job {
    Job {
        command: command.into(),
        directory: None,
        env: BTreeMap::from([("GREETING".into(), "hé".into())]),
        files: BTreeMap::from([("secret.py".into(), SDK.into())]),
        time_limit: Duration::from_secs(20),
        internet: true,
        talks: false,
        keep_newest: false,
        hide: Vec::new(),
    }
}

/// A command that is spoken with, such as a local MCP server.
async fn holds_a_conversation(place: &Place) {
    let talk = async |command: &str, stop: watch::Receiver<bool>, say: &[&str], wait: bool| {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("out");
        let (tell, input) = tokio::sync::mpsc::channel(8);
        let (output, mut hear) = tokio::sync::mpsc::channel(8);
        let io = Io {
            services: Arc::new(Echo),
            output: &path,
            limit: 1 << 20,
            stop,
            talk: Some(secret_exec::Talk { input, output }),
        };
        let job = Job {
            talks: true,
            ..job(command)
        };
        let run = async {
            match place {
                Place::Host(h) => h.run(&job, io).await,
                Place::Sandbox(s, id, limits) => s.run(*id, limits, &job, io).await,
            }
        };
        let speak = async {
            for text in say {
                let _ = tell.send(text.as_bytes().to_vec()).await;
            }
            if wait {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            drop(tell);
        };
        let listen = async {
            let mut heard = Vec::new();
            while let Some(data) = hear.recv().await {
                heard.extend(data);
            }
            String::from_utf8(heard).unwrap()
        };
        let work = async { tokio::join!(run, listen) };
        tokio::pin!(work);
        let (exit, heard) = tokio::select! {
            done = &mut work => done,
            _ = speak => work.await,
        };
        let saved = std::fs::read_to_string(&path).unwrap();
        (exit.unwrap(), heard, saved)
    };
    let (_keep, never) = watch::channel(false);
    // Not every login shell understands this.
    let command =
        "sh -c 'echo note >&2; while read -r line; do echo \"got $line\"; done; echo end'";
    let (exit, heard, saved) = talk(command, never, &["one\n", "tw", "o\n"], false).await;
    assert_eq!(
        (exit.code, heard.as_str(), saved.as_str()),
        (Some(0), "got one\ngot two\nend\n", "note\n")
    );

    // One that never reads can still be stopped.
    let (stop, stopping) = watch::channel(false);
    let large = "x".repeat(300_000);
    let soon = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        stop.send_replace(true);
    };
    let start = Instant::now();
    let say = [large.as_str()];
    let ((exit, ..), ()) = tokio::join!(talk("sleep 50", stopping, &say, true), soon);
    assert!(
        exit.stopped && start.elapsed() < Duration::from_secs(15),
        "{exit:?}"
    );
}

/// What must hold wherever a command runs.
async fn basics(place: &Place) {
    let (exit, text) = place.sh("echo $GREETING; echo oops >&2; exit 3").await;
    assert_eq!((exit.code, text.as_str()), (Some(3), "hé\noops\n"));

    let code = "import secret\nprint(secret.add_memory(text='x'))\ntry: secret.forbidden()\nexcept secret.ToolError as e: print('no:', e)";
    let (exit, text) = place.python(code).await;
    assert_eq!(
        text, "add_memory {\"text\":\"x\"}\nno: forbidden {}\n",
        "{exit:?}"
    );

    // Time limits and stopping also end what the command started.
    let marker = format!("7{}", Uuid::new_v4().as_u128() % 1_000_000);
    let mut slow = job(&format!("sleep {marker} & sleep {marker}"));
    slow.time_limit = Duration::from_millis(700);
    let (_keep, never) = watch::channel(false);
    let (exit, _) = place.go(slow.clone(), never, 1000).await;
    assert!(exit.unwrap().timed_out);
    slow.time_limit = Duration::from_secs(30);
    let (stop, stopping) = watch::channel(false);
    let started = Instant::now();
    let ((exit, _), _) = tokio::join!(place.go(slow.clone(), stopping, 1000), async {
        tokio::time::sleep(Duration::from_millis(700)).await;
        stop.send_replace(true);
    });
    assert!(exit.unwrap().stopped && started.elapsed() < Duration::from_secs(10));
    // Even if Secret itself forgets about it.
    let (_keep, never) = watch::channel(false);
    let _ = tokio::time::timeout(Duration::from_millis(900), place.go(slow, never, 1000)).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let look = format!(
        "import os, subprocess\nout = ''.join(open(f'/proc/{{p}}/cmdline').read() for p in os.listdir('/proc') if p.isdigit()) if os.path.exists('/proc') else subprocess.run(['ps', '-axo', 'command'], capture_output=True, text=True).stdout\nprint(out.count('sleep') and '{}' + '{}' in out)",
        &marker[..2],
        &marker[2..]
    );
    let (_, text) = place.python(&look).await;
    assert!(
        ["False", "0"].contains(&text.trim()),
        "still running: {text}"
    );

    // Endless output is cut, and does not stop the command.
    let (_keep, never) = watch::channel(false);
    let many = job("i=0; while [ $i -lt 3000 ]; do echo 0123456789; i=$((i+1)); done; exit 5");
    let many = Job {
        command: format!("/bin/sh -c '{}'", many.command),
        ..many
    };
    let (exit, text) = place.go(many, never, 1000).await;
    let exit = exit.unwrap();
    assert!(exit.output_cut && exit.code == Some(5) && text.len() == 1000);
}

#[tokio::test]
async fn commands_run_on_this_machine() {
    // Not needed by commands, and may hold passwords.
    let place = Place::Host(Host::default());
    basics(&place).await;
    holds_a_conversation(&place).await;
    let (_, text) = place.sh("env").await;
    assert!(!text.contains("CARGO"), "{text}");
    assert!(place.sh("cd /; echo $HOME").await.1.starts_with('/'));
}

#[tokio::test]
async fn commands_run_in_a_sandbox_and_cannot_leave_it() {
    let Some(place) = Place::sandbox().await else {
        return;
    };
    basics(&place).await;
    holds_a_conversation(&place).await;

    // Nothing of this machine is there.
    let home = std::env::var("HOME").unwrap();
    let (exit, _) = place.sh(&format!("ls {home}")).await;
    assert_ne!(exit.code, Some(0));
    let (_, text) = place.sh("ls /sys/class/net; id -u; grep Cap /proc/self/status; touch /usr/x /etc/x; cat /proc/mounts").await;
    assert!(text.starts_with("lo\n1000\n"), "only loopback: {text}");
    assert!(
        text.matches("0000000000000000").count() == 5,
        "no capabilities: {text}"
    );
    assert!(text.matches("Read-only file system").count() == 2, "{text}");
    assert!(!text.contains("virtiofs"), "nothing is shared: {text}");
    let (_, text) = place.sh("env").await;
    assert!(!text.contains("CARGO") && !text.contains(&home), "{text}");

    // Services of this machine and its network cannot be reached, directly or
    // through the proxy. A public site can.
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let code = format!("
import socket, urllib.request, urllib.error
for host in ['127.0.0.1', '192.168.64.1', '192.168.65.1', '10.0.0.1', '1.1.1.1', 'host.docker.internal']:
    try: socket.create_connection((host, {port}), 1); print('REACHED', host)
    except OSError: pass
opener = urllib.request.build_opener(urllib.request.ProxyHandler())
for host in ['127.0.0.1', 'localhost', '192.168.64.1', '[::1]', '0.0.0.0', 'localtest.me']:
    for scheme in ['http', 'https']:
        try: opener.open(f'{{scheme}}://{{host}}:{port}/', timeout=5); print('REACHED', host)
        except urllib.error.HTTPError as e: print(e.code)
        except OSError as e: print('403' if '403' in str(e) else e)
print(len(opener.open('https://example.com/', timeout=15).read()) > 100)
print(len(opener.open('http://example.com/', timeout=15).read()) > 100)
");
    let accepted = tokio::spawn(async move { listener.accept().await.map(|_| ()) });
    let (exit, text) = place.python(&code).await;
    assert_eq!(
        text,
        format!("{}True\nTrue\n", "403\n".repeat(12)),
        "{exit:?}"
    );
    assert!(
        !accepted.is_finished(),
        "something connected to this machine"
    );
    accepted.abort();

    // One user cannot use up the machine.
    let bomb = "import os,time\nn=0\ntry:\n  while n<1000:\n    if os.fork()==0: time.sleep(9); os._exit(0)\n    n+=1\nexcept OSError: print('stopped', n<128)";
    assert_eq!(place.python(bomb).await.1, "stopped True\n");
    let (exit, _) = place.python("print(len(bytearray(3*10**9)))").await;
    assert_ne!(exit.code, Some(0));
    let (exit, text) = place
        .sh("dd if=/dev/zero of=big bs=1M count=1500 2>&1; rm -f big")
        .await;
    assert!(text.contains("No space left"), "{exit:?} {text}");

    // Files stay between runs, and are gone after erasing. Others start empty.
    place.sh("echo mine > note").await;
    let Place::Sandbox(all, id, limits) = &place else {
        unreachable!()
    };
    all.rest(Duration::ZERO).await;
    assert!(!all.state(*id).await.running);
    assert_eq!(place.sh("cat note").await.1, "mine\n");
    let stranger = Uuid::new_v4();
    let other = Place::Sandbox(all.clone(), stranger, limits.clone());
    assert_ne!(other.sh("cat note").await.0.code, Some(0));
    all.remove_leftovers().await;
    assert!(all.state(*id).await.running, "in use, so not a leftover");
    all.stop(*id, true).await.unwrap();
    assert_ne!(place.sh("cat note").await.0.code, Some(0));

    // If it is not available, nothing runs.
    let missing = Limits {
        image: "docker.io/library/none:0".into(),
        ..limits.clone()
    };
    let nowhere = Place::Sandbox(all.clone(), Uuid::new_v4(), missing);
    let (_keep, never) = watch::channel(false);
    let (exit, _) = nowhere.go(job("echo hi"), never, 100).await;
    assert!(matches!(exit, Err(ExecError::Unavailable(_))));

    all.stop_all().await;
    for id in [*id, stranger] {
        all.stop(id, true).await.unwrap();
    }
}

#[tokio::test]
async fn long_output_can_be_read_in_parts() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("out");
    std::fs::write(&path, format!("start{}end", "é".repeat(5000))).unwrap();
    let short = excerpt(&path, 300).await.unwrap();
    assert!(short.cut && short.text.starts_with("start") && short.text.ends_with("end"));
    assert!(!excerpt(&path, 20_000).await.unwrap().cut);
    let (mut all, mut offset) = (String::new(), Some(0));
    while let Some(from) = offset {
        let (text, next) = page(&path, from, 1000).await.unwrap();
        all += &text;
        offset = next;
    }
    assert_eq!(all, std::fs::read_to_string(&path).unwrap());
}

#[tokio::test]
async fn long_logs_keep_their_newest_part() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("out");
    let (_keep, stop) = watch::channel(false);
    let io = Io {
        services: Arc::new(Echo),
        output: &path,
        limit: 400_000,
        stop,
        talk: None,
    };
    let job = Job {
        keep_newest: true,
        ..job("python3 -c 'for i in range(1, 50001): print(\"line\", i)'")
    };
    let exit = Host::default().run(&job, io).await.unwrap();
    assert_eq!(exit.code, Some(0));
    let end = secret_exec::tail(&path, 100_000).await.unwrap();
    assert!(end.ends_with("line 49999\nline 50000\n"));
    assert_eq!(end.len(), 100_000);
    let size = |p: &std::path::Path| std::fs::metadata(p).unwrap().len();
    assert!(size(&path) + size(&secret_exec::older(&path)) <= 400_000);
}
