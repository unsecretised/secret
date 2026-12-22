//! Works on documents in a process of its own. A document made to crash or
//! hang a parser then takes down only that, and not the server.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;

use super::{Content, Edit, Problem, Result, problem};

/// How long one document may take.
const LIMIT: Duration = Duration::from_secs(60);
/// The most that comes back, in bytes.
const MAX_REPLY: u64 = 1 << 30;

static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
/// Documents are held in memory, so only a few at once.
static PLACES: Semaphore = Semaphore::const_new(4);

/// Says which program answers `document` with [`serve`]. Without this, which
/// is only right for tests, documents are handled in this process.
pub fn use_program(program: PathBuf) {
    let _ = PROGRAM.set(program);
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Read,
    /// A web page and its address.
    Page(String),
    Edit(Vec<Edit>),
    Merge,
    Unpack(Option<Vec<String>>),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Content(Content),
    /// Names of the files that follow.
    Files(Vec<String>),
    Problem(String),
}

fn answer(request: &Request, files: &[Vec<u8>]) -> (Reply, Vec<Vec<u8>>) {
    let one = files.first().map(Vec::as_slice).unwrap_or_default();
    let single = |bytes| vec![(String::new(), bytes)];
    let result = match request {
        Request::Read => match super::read(one) {
            Ok(content) => return (Reply::Content(content), Vec::new()),
            Err(error) => Err(error),
        },
        Request::Page(url) => {
            let text = super::html::to_text(one, url);
            let kind = super::Kind::Text;
            let sections = vec![(String::new(), text)];
            return (Reply::Content(Content { kind, sections }), Vec::new());
        }
        Request::Edit(edits) => super::edit(one, edits).map(single),
        Request::Merge => super::merge_pdfs(files).map(single),
        Request::Unpack(names) => super::unpack(one, names.as_deref()),
    };
    match result {
        Ok(files) => {
            let (names, contents) = files.into_iter().unzip();
            (Reply::Files(names), contents)
        }
        Err(error) => (Reply::Problem(error.to_string()), Vec::new()),
    }
}

/// Each piece after its length.
fn pack(first: &impl Serialize, rest: &[Vec<u8>]) -> Vec<u8> {
    let first = serde_json::to_vec(first).expect("plain data");
    let mut out = Vec::new();
    for piece in std::iter::once(&first).chain(rest) {
        out.extend((piece.len() as u64).to_be_bytes());
        out.extend(piece);
    }
    out
}

fn split<T: for<'a> Deserialize<'a>>(mut bytes: &[u8]) -> Option<(T, Vec<Vec<u8>>)> {
    let mut pieces = Vec::new();
    while let Some((length, rest)) = bytes.split_first_chunk() {
        let length = usize::try_from(u64::from_be_bytes(*length)).ok()?;
        let (piece, rest) = rest.split_at_checked(length)?;
        pieces.push(piece.to_vec());
        bytes = rest;
    }
    if pieces.is_empty() || !bytes.is_empty() {
        return None;
    }
    let first = serde_json::from_slice(&pieces.remove(0)).ok()?;
    Some((first, pieces))
}

/// The other side: answers one request from stdin on stdout.
pub fn serve() -> io::Result<()> {
    let mut asked = Vec::new();
    io::stdin().read_to_end(&mut asked)?;
    let Some((request, files)) = split(&asked) else {
        return Err(io::Error::other("not a request from Secret"));
    };
    let (reply, contents) = answer(&request, &files);
    io::stdout().write_all(&pack(&reply, &contents))
}

async fn ask(request: Request, files: Vec<Vec<u8>>) -> Result<(Reply, Vec<Vec<u8>>)> {
    let failed = || problem("the file could not be handled; it may be damaged");
    let _place = PLACES.acquire().await.expect("never closed");
    let Some(program) = PROGRAM.get() else {
        let work = tokio::task::spawn_blocking(move || answer(&request, &files));
        return work.await.map_err(|_| failed());
    };
    let message = pack(&request, &files);
    drop(files);
    let mut child = tokio::process::Command::new(program)
        .arg("document")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            tracing::error!(%error, "could not start the program for documents");
            failed()
        })?;
    let mut stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    let talk = async move {
        // It reads everything before it writes anything.
        stdin.write_all(&message).await?;
        drop(stdin);
        let mut reply = Vec::new();
        stdout.take(MAX_REPLY).read_to_end(&mut reply).await?;
        io::Result::Ok(reply)
    };
    let reply = match tokio::time::timeout(LIMIT, talk).await {
        Err(_) => return Err(problem("the file took too long to handle")),
        Ok(reply) => reply.map_err(|_| failed())?,
    };
    split(&reply).ok_or_else(failed)
}

fn files_of(reply: (Reply, Vec<Vec<u8>>)) -> Result<Vec<(String, Vec<u8>)>> {
    match reply {
        (Reply::Files(names), contents) => Ok(names.into_iter().zip(contents).collect()),
        (Reply::Problem(text), _) => Err(problem(text)),
        (Reply::Content(_), _) => Err(problem("unexpected answer")),
    }
}

fn only(mut files: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>> {
    let (_, contents) = files.pop().ok_or_else(|| problem("unexpected answer"))?;
    Ok(contents)
}

pub async fn read(file: Vec<u8>) -> Result<Content> {
    content(Request::Read, file).await
}

/// The text of a web page, with its links.
pub async fn read_page(html: Vec<u8>, url: &str) -> Result<String> {
    let mut sections = content(Request::Page(url.into()), html).await?.sections;
    Ok(sections.pop().map(|(_, text)| text).unwrap_or_default())
}

async fn content(request: Request, file: Vec<u8>) -> Result<Content> {
    match ask(request, vec![file]).await?.0 {
        Reply::Content(content) => Ok(content),
        Reply::Problem(text) => Err(Problem(text)),
        Reply::Files(_) => Err(problem("unexpected answer")),
    }
}

pub async fn edit(file: Vec<u8>, edits: Vec<Edit>) -> Result<Vec<u8>> {
    only(files_of(ask(Request::Edit(edits), vec![file]).await?)?)
}

pub async fn merge_pdfs(files: Vec<Vec<u8>>) -> Result<Vec<u8>> {
    only(files_of(ask(Request::Merge, files).await?)?)
}

pub async fn unpack(file: Vec<u8>, names: Option<Vec<String>>) -> Result<Vec<(String, Vec<u8>)>> {
    files_of(ask(Request::Unpack(names), vec![file]).await?)
}
