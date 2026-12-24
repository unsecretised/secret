//! Talking to `runner.py`, wherever it runs.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::hide::Hider;
use crate::{ExecError, Result, address};

/// The largest frame accepted. The other side may be hostile.
const MAX_FRAME: usize = 16 << 20;
/// Connections and calls open at once.
const MAX_STREAMS: usize = 256;

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    /// For the shell of the user it runs as.
    pub command: String,
    /// Made if it does not exist. `None` for the default.
    pub directory: Option<String>,
    pub env: BTreeMap<String, String>,
    /// Put in a new folder, `$SECRET_FILES`, and removed at the end.
    pub files: BTreeMap<String, String>,
    #[serde(rename = "timeout", serialize_with = "seconds")]
    pub time_limit: Duration,
    /// Give it access to the internet, through Secret.
    #[serde(rename = "proxy")]
    pub internet: bool,
    /// Its input and output are [`Io::talk`]. Only errors are saved.
    pub talks: bool,
    /// Once there is too much output, the oldest is dropped, not the newest.
    #[serde(skip)]
    pub keep_newest: bool,
    /// Replaced wherever they are in what it prints.
    #[serde(skip)]
    pub hide: Vec<String>,
}

fn seconds<S: serde::Serializer>(d: &Duration, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_f64(d.as_secs_f64())
}

/// How a command ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Exit {
    pub code: Option<i32>,
    /// It was killed by this signal.
    pub signal: Option<i32>,
    pub timed_out: bool,
    /// Someone asked it to stop.
    pub stopped: bool,
    /// It could not be started.
    pub error: Option<String>,
    /// There was more output than was saved.
    #[serde(default)]
    pub output_cut: bool,
}

pub type Reply<'a> = Pin<Box<dyn Future<Output = (bool, String)> + Send + 'a>>;

/// What a command may ask of Secret while it runs.
pub trait Services: Send + Sync + 'static {
    /// Uses a tool. Returns whether it worked, and its answer.
    fn call(&self, tool: String, arguments: String) -> Reply<'_>;
}

struct Frame(u8, u32, Vec<u8>);

type Frames = mpsc::Sender<Frame>;

/// What a command is connected to.
pub struct Io<'a> {
    pub services: Arc<dyn Services>,
    /// Where to save everything it prints.
    pub output: &'a Path,
    /// The most to save, in bytes.
    pub limit: u64,
    /// Set to true to stop it.
    pub stop: watch::Receiver<bool>,
    /// For a job that talks.
    pub talk: Option<Talk>,
}

/// The other end of a command's input and output.
pub struct Talk {
    /// What it is told. Its input closes when the sender is gone.
    pub input: mpsc::Receiver<Vec<u8>>,
    /// What it says. It is lost if nobody receives it.
    pub output: mpsc::Sender<Vec<u8>>,
}

/// How long someone may take to receive what a command says.
const PATIENCE: Duration = Duration::from_secs(60);

/// Runs `job` through `program`, which must start `runner.py`. If this is
/// dropped, the runner notices and kills the command.
pub(crate) async fn run(mut program: Command, job: &Job, io: Io<'_>) -> Result<Exit> {
    let Io {
        services,
        output,
        limit,
        mut stop,
        talk,
    } = io;
    let mut child = program
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Not killed when dropped: the runner must live to clean up, which it
        // does as soon as its input closes.
        .spawn()?;
    let mut to_runner = BufWriter::new(child.stdin.take().expect("piped"));
    let mut from_runner = child.stdout.take().expect("piped");
    let mut complaints = child.stderr.take().expect("piped");

    let (send, mut outbox) = mpsc::channel::<Frame>(64);
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        while let Some(Frame(kind, stream, data)) = outbox.recv().await {
            let mut header = vec![kind];
            header.extend(stream.to_be_bytes());
            header.extend((data.len() as u32).to_be_bytes());
            let sent = async {
                to_runner.write_all(&header).await?;
                to_runner.write_all(&data).await?;
                to_runner.flush().await
            };
            if sent.await.is_err() {
                return; // The runner is gone, which the reader notices.
            }
        }
    });
    let (complained, complaint) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let mut text = Vec::new();
        let _ = (&mut complaints).take(4000).read_to_end(&mut text).await;
        let _ = complained.send(String::from_utf8_lossy(&text).trim().to_owned());
        let _ = tokio::io::copy(&mut complaints, &mut tokio::io::sink()).await;
    });
    let start = serde_json::to_vec(job).expect("plain data");
    // Fails only if the runner is gone, which the reader notices.
    let _ = send.send(Frame(b'S', 0, start)).await;

    let says = talk.map(|Talk { mut input, output }| {
        let send = send.clone();
        tasks.spawn(async move {
            while let Some(data) = input.recv().await {
                // Nothing would mean the end.
                if !data.is_empty() && send.send(Frame(b'I', 0, data)).await.is_err() {
                    return;
                }
            }
            let _ = send.send(Frame(b'I', 0, Vec::new())).await;
        });
        output
    });

    let mut file = tokio::fs::File::create(output).await?;
    let mut saved = 0u64;
    let mut cut = false;
    let mut hider = Hider::new(&job.hide);
    let mut streams: HashMap<u32, mpsc::Sender<Vec<u8>>> = HashMap::new();
    let mut stopping = false;
    let grace = tokio::time::sleep(job.time_limit + Duration::from_secs(60));
    tokio::pin!(grace);
    let mut reading = Box::pin(read_frame(&mut from_runner));
    let exit = loop {
        let frame = tokio::select! {
            frame = &mut reading => frame,
            asked = async { stop.wait_for(|s| *s).await.is_ok() }, if !stopping => {
                // Whoever could ask is gone, so nobody will.
                stopping = true;
                if asked {
                    let _ = send.send(Frame(b'K', 0, Vec::new())).await;
                    grace.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(20));
                }
                continue;
            }
            _ = &mut grace => break None,
        };
        let Some((Frame(kind, stream, data), reader)) = frame else {
            break None;
        };
        reading = Box::pin(read_frame(reader));
        // Not by the streams it says it has: whatever runs in a sandbox can
        // also send frames itself, with any number.
        while tasks.try_join_next().is_some() {}
        let has_room = tasks.len() < MAX_STREAMS;
        match kind {
            b'1' => {
                let data = hider.pass(data);
                if job.keep_newest && saved > 0 && saved + data.len() as u64 > limit / 2 {
                    // Half is in the file before this one.
                    file.flush().await?;
                    tokio::fs::rename(output, older(output)).await?;
                    file = tokio::fs::File::create(output).await?;
                    saved = 0;
                }
                let room = limit.saturating_sub(saved).min(data.len() as u64);
                file.write_all(&data[..room as usize]).await?;
                saved += room;
                cut |= room < data.len() as u64;
            }
            b'2' => {
                if let Some(says) = &says
                    && let Err(mpsc::error::SendTimeoutError::Timeout(_)) =
                        says.send_timeout(data, PATIENCE).await
                {
                    break None;
                }
            }
            b'X' => break serde_json::from_slice::<Exit>(&data).ok(),
            b'N' if job.internet && has_room => {
                let (to_server, inbox) = mpsc::channel(64);
                streams.insert(stream, to_server);
                let address = String::from_utf8_lossy(&data).into_owned();
                tasks.spawn(connection(address, stream, inbox, send.clone()));
            }
            b'Q' if has_room => {
                let (services, send) = (services.clone(), send.clone());
                tasks.spawn(async move {
                    let reply = answer(&*services, &data).await;
                    let _ = send.send(Frame(b'D', stream, reply)).await;
                    let _ = send.send(Frame(b'C', stream, Vec::new())).await;
                });
            }
            b'N' | b'Q' => {
                // Waiting here would be waiting for the one who asks too much.
                let _ = send.try_send(Frame(b'C', stream, Vec::new()));
            }
            b'D' => {
                if let Some(to_server) = streams.get(&stream) {
                    // A server may take nothing for hours. The command can
                    // still be stopped.
                    let taken = tokio::select! {
                        sent = to_server.send(data) => sent.is_ok(),
                        _ = stop.wait_for(|s| *s), if !stopping => false,
                        _ = &mut grace => break None,
                    };
                    if !taken {
                        streams.remove(&stream);
                    }
                }
            }
            b'C' => {
                streams.remove(&stream);
            }
            _ => {}
        }
        // Forget connections that ended from the other side.
        streams.retain(|_, s| !s.is_closed());
    };
    let rest = hider.finish();
    let room = limit.saturating_sub(saved).min(rest.len() as u64);
    file.write_all(&rest[..room as usize]).await?;
    cut |= room < rest.len() as u64;
    file.flush().await?;
    drop(send);
    // Closes its input, so a runner that is still there kills the command.
    drop(tasks);
    match exit {
        Some(exit) => Ok(Exit {
            output_cut: cut,
            ..exit
        }),
        None => {
            let left = tokio::time::timeout(Duration::from_secs(10), child.wait());
            if left.await.is_err() {
                let _ = child.start_kill();
            }
            let why = complaint.await.unwrap_or_default();
            Err(ExecError::Unavailable(
                format!("the command was lost. {why}").trim().into(),
            ))
        }
    }
}

/// Where output goes that was replaced by newer.
pub fn older(output: &Path) -> PathBuf {
    output.with_extension("old")
}

/// `None` at the end, or if the other side breaks the rules.
async fn read_frame<R: AsyncReadExt + Unpin>(mut from: R) -> Option<(Frame, R)> {
    let mut header = [0; 9];
    from.read_exact(&mut header).await.ok()?;
    let stream = u32::from_be_bytes(header[1..5].try_into().expect("four bytes"));
    let length = u32::from_be_bytes(header[5..].try_into().expect("four bytes")) as usize;
    if length > MAX_FRAME {
        return None;
    }
    let mut data = vec![0; length];
    from.read_exact(&mut data).await.ok()?;
    Some((Frame(header[0], stream, data), from))
}

async fn answer(services: &dyn Services, request: &[u8]) -> Vec<u8> {
    #[derive(Deserialize)]
    struct Request {
        tool: String,
        arguments: serde_json::Value,
    }
    let (ok, text) = match serde_json::from_slice::<Request>(request) {
        Ok(r) => services.call(r.tool, r.arguments.to_string()).await,
        Err(error) => (false, format!("not a valid request: {error}")),
    };
    serde_json::to_vec(&serde_json::json!({ "ok": ok, "text": text })).expect("plain data")
}

/// Carries one connection for the command.
async fn connection(
    address: String,
    stream: u32,
    mut inbox: mpsc::Receiver<Vec<u8>>,
    send: Frames,
) {
    let limit = Duration::from_secs(20);
    let connected = tokio::time::timeout(limit, address::connect(&address)).await;
    let socket: TcpStream = match connected.unwrap_or_else(|_| Err("timed out".into())) {
        Ok(socket) => socket,
        Err(reason) => {
            let _ = send.send(Frame(b'D', stream, reason.into_bytes())).await;
            let _ = send.send(Frame(b'C', stream, Vec::new())).await;
            return;
        }
    };
    let _ = send.send(Frame(b'O', stream, Vec::new())).await;
    let (mut from_server, mut to_server) = socket.into_split();
    let up = async {
        while let Some(data) = inbox.recv().await {
            if to_server.write_all(&data).await.is_err() {
                break;
            }
        }
        let _ = to_server.shutdown().await;
    };
    let down = async {
        let mut buffer = vec![0; 65536];
        while let Ok(count @ 1..) = from_server.read(&mut buffer).await {
            if send
                .send(Frame(b'D', stream, buffer[..count].to_vec()))
                .await
                .is_err()
            {
                break;
            }
        }
        let _ = send.send(Frame(b'C', stream, Vec::new())).await;
    };
    // The server's side decides when it is over: a client may finish sending
    // long before the answer is complete.
    tokio::select! {
        _ = down => {}
        _ = async { up.await; std::future::pending::<()>().await } => {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Never answers, and counts who waits.
    #[derive(Default)]
    struct Slow(AtomicUsize);

    impl Services for Slow {
        fn call(&self, _: String, _: String) -> Reply<'_> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::pending())
        }
    }

    /// Runs `code` in place of the runner, as if a command had taken it over.
    async fn taken_over(code: &str, stop: watch::Receiver<bool>) -> (Result<Exit>, usize) {
        let folder = tempfile::tempdir().unwrap();
        let start = "import os, struct, sys, time\ndef send(kind, stream=0, data=b'', length=None):\n    os.write(1, struct.pack('>cII', kind, stream, len(data) if length is None else length) + data)\n";
        let mut program = Command::new("python3");
        program.args(["-I", "-c", &format!("{start}{code}")]);
        let job = Job {
            command: String::new(),
            directory: None,
            env: BTreeMap::new(),
            files: BTreeMap::new(),
            time_limit: Duration::from_secs(60),
            internet: true,
            talks: false,
            keep_newest: false,
            hide: Vec::new(),
        };
        let slow = Arc::new(Slow::default());
        let io = Io {
            services: slow.clone(),
            output: &folder.path().join("out"),
            limit: 1000,
            stop,
            talk: None,
        };
        let done = tokio::time::timeout(Duration::from_secs(15), run(program, &job, io)).await;
        (
            done.expect("cannot be stopped"),
            slow.0.load(Ordering::SeqCst),
        )
    }

    #[tokio::test]
    async fn a_runner_that_was_taken_over_cannot_harm_the_server() {
        let (_keep, never) = watch::channel(false);
        // Asks for more than anyone needs, always under the same number.
        let flood = "
for _ in range(20000): send(b'Q', 7, b'{\"tool\":\"t\",\"arguments\":{}}')
send(b'X', 0, b'{\"code\":0,\"signal\":null,\"timed_out\":false,\"stopped\":false,\"error\":null}')
time.sleep(1)";
        let (exit, calls) = taken_over(flood, never.clone()).await;
        assert_eq!(exit.unwrap().code, Some(0));
        assert!((1..=MAX_STREAMS).contains(&calls), "{calls} at once");
        // Breaks the rules.
        for bad in [
            "send(b'1', 0, b'', 4294967295)\ntime.sleep(1)",
            "os.write(1, os.urandom(100000))",
            "send(b'X', 0, b'nonsense')",
            "send(b'X', 0, b'{}' , 3)",
        ] {
            let (exit, _) = taken_over(bad, never.clone()).await;
            assert!(
                exit.is_err() || exit.is_ok_and(|e| e.code != Some(0)),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn a_command_can_be_stopped_while_a_server_takes_nothing() {
        let (stop, asked) = watch::channel(false);
        let code = "
send(b'N', 1, b'stuck')
data = b'x' * 60000
def told():
    import select
    return select.select([0], [], [], 0)[0]
os.set_blocking(1, False)
frame = struct.pack('>cII', b'D', 1, len(data)) + data
end = time.time() + 14
view = memoryview(frame * 200)
while time.time() < end:
    try: view = view[os.write(1, view):] or memoryview(frame)
    except BlockingIOError: time.sleep(.01)
    if told() and b'K' in os.read(0, 1 << 16): break
os.set_blocking(1, True)
";
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            stop.send_replace(true);
            tokio::time::sleep(Duration::from_secs(20)).await;
        });
        let begun = std::time::Instant::now();
        let (exit, _) = taken_over(code, asked).await;
        assert!(exit.is_err());
        assert!(
            begun.elapsed() < Duration::from_secs(8),
            "{:?}",
            begun.elapsed()
        );
    }
}
