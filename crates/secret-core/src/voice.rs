//! Speaking with the assistant: writes down what is said while it is being
//! said, and reads answers aloud while they are being written.

use std::collections::VecDeque;
use std::pin::Pin;
use std::time::Duration;

use secret_db::begin;
use secret_db::dictionary::{self, Word};
use secret_models::{ModelServiceError, Role, SPEECH_RATE, SpeechStream, Target, Voice};
use secret_settings::{Context, keys};
use secret_tools::NewWord;
use secret_types::Actor;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use uuid::Uuid;

use crate::approvals::explain;
use crate::chats::owner;
use crate::engine::Engine;
use crate::hearing::{self, RATE, Utterances};
use crate::spoken::{self, Sentences};
use crate::{CoreError, Result};

/// For one piece of speech.
const TRANSCRIPTION_LIMIT: Duration = Duration::from_secs(60);
/// So much new sound is worth another look at what is being said.
const STEP: usize = RATE * 6 / 10;
/// Seconds of speech that may wait for a slow model.
const MAX_WAITING: usize = 180;
/// Microphones of one user.
const MAX_LISTENING: usize = 4;
/// Silence is sent this often while there is nothing to say, because
/// connections that are idle get closed.
const SILENCE: Duration = Duration::from_secs(10);
const MAX_TEXT: usize = 20_000;

impl Engine {
    pub async fn dictionary(&self, actor: &Actor) -> Result<Vec<Word>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(dictionary::list(&mut tx, owner(actor)).await?)
    }

    pub async fn save_word(&self, actor: &Actor, new: NewWord) -> Result<Word> {
        let saved = secret_tools::dictionary::save(&self.0.pool, actor, new).await;
        saved.map_err(explain)
    }

    pub async fn delete_word(&self, actor: &Actor, word: &str) -> Result<()> {
        match secret_tools::dictionary::delete(&self.0.pool, actor, word).await? {
            true => Ok(()),
            false => Err(CoreError::NotFound("word")),
        }
    }

    async fn targets(&self, actor: &Actor, role: Role) -> Result<Vec<Target>> {
        let mut targets = Vec::new();
        for id in self.0.models.candidates(actor, role, None).await? {
            targets.push(self.0.models.target(actor, id).await?);
        }
        Ok(targets)
    }

    // ---- Listening ----

    /// Starts to write down what a microphone picks up.
    pub async fn listen(&self, actor: &Actor) -> Result<Listening> {
        let targets = self.targets(actor, Role::Transcription).await?;
        let place = Place::take(self, owner(actor))?;
        Ok(Listening {
            engine: self.clone(),
            actor: *actor,
            targets,
            sound: Utterances::default(),
            odd: None,
            looked_at: 0,
            job: None,
            said: Vec::new(),
            ended: false,
            _place: place,
        })
    }

    async fn write_down(
        self,
        actor: Actor,
        targets: Vec<Target>,
        samples: Vec<i16>,
    ) -> Result<String> {
        // Read again each time, as the assistant may just have learnt a word.
        let words = self.dictionary(&actor).await?;
        let hint = spoken::hint(&words);
        let wav = hearing::wav(&samples);
        let mut failed = ModelServiceError::NoModel(Role::Transcription);
        for target in &targets {
            let models = &self.0.models;
            let text = models.transcribe(target, wav.clone(), &hint, TRANSCRIPTION_LIMIT);
            match text.await {
                Ok(text) => return Ok(spoken::as_written(&text, &words)),
                Err(error) => {
                    tracing::warn!(%error, model = target.model, "could not transcribe");
                    failed = error;
                }
            }
        }
        Err(failed.into())
    }

    // ---- Speaking ----

    /// Reads an answer aloud from its start, while it is being written.
    pub async fn speak_run(&self, actor: &Actor, run_id: Uuid) -> Result<Speech> {
        let events = self.events(actor, run_id, 0).await?;
        let mut events = events.ok_or(CoreError::EventsGone)?;
        let (mut speaker, sound) = self.speaker(actor).await?;
        Ok(Speech::new(sound, speaker.sound.clone(), async move {
            let mut sentences = Sentences::default();
            while let Some(event) = events.next().await? {
                let ready = match event.kind.as_str() {
                    "text" => sentences.push(event.data["text"].as_str().unwrap_or("")),
                    // What was said before a tool is used is complete.
                    "tool_start" | "approval" | "question" | "done" => sentences.finish(),
                    _ => continue,
                };
                for piece in ready {
                    speaker.say(&piece).await?;
                }
            }
            Ok(())
        }))
    }

    /// Reads any text aloud.
    pub async fn speak(&self, actor: &Actor, text: &str) -> Result<Speech> {
        if text.chars().count() > MAX_TEXT {
            return Err(CoreError::Invalid(
                "text must be at most 20,000 characters".into(),
            ));
        }
        let mut sentences = Sentences::default();
        let mut pieces = sentences.push(text);
        pieces.extend(sentences.finish());
        if pieces.is_empty() {
            return Err(CoreError::Invalid("there is nothing to say".into()));
        }
        let (mut speaker, sound) = self.speaker(actor).await?;
        Ok(Speech::new(sound, speaker.sound.clone(), async move {
            for piece in pieces {
                speaker.say(&piece).await?;
            }
            Ok(())
        }))
    }

    async fn speaker(&self, actor: &Actor) -> Result<(Speaker, Sound)> {
        let context = Context {
            user: actor.user_id,
            ..Context::default()
        };
        let mut settings = self.0.settings.get_all(actor, &context).await?;
        let mut setting = |key: &str| settings.remove(key).expect("a defined key").value;
        let voice = Voice {
            name: setting(keys::VOICE_SPEAKER).as_str().unwrap_or("").into(),
            style: setting(keys::VOICE_STYLE).as_str().unwrap_or("").into(),
            speed: setting(keys::VOICE_SPEED).as_f64().unwrap_or(100.0) / 100.0,
        };
        // Sound comes faster than it is played. This much may wait.
        let (sound, receiver) = mpsc::channel(256);
        let speaker = Speaker {
            engine: self.clone(),
            actor: *actor,
            targets: self.targets(actor, Role::Speech).await?.into(),
            voice,
            sound,
        };
        Ok((speaker, receiver))
    }
}

type Sound = mpsc::Receiver<Result<Vec<u8>>>;

/// Says one piece after the other.
struct Speaker {
    engine: Engine,
    actor: Actor,
    /// Best first. Those that fail are not tried again.
    targets: VecDeque<Target>,
    voice: Voice,
    sound: mpsc::Sender<Result<Vec<u8>>>,
}

impl Speaker {
    async fn say(&mut self, text: &str) -> Result<()> {
        let words = self.engine.dictionary(&self.actor).await?;
        let text = spoken::as_said(text, &words);
        let (first, mut stream) = self.start(&text).await?;
        let mut next = first;
        while let Some(sound) = next {
            if self.sound.send(Ok(sound)).await.is_err() {
                break; // Nobody listens any more, so this task is about to end.
            }
            next = stream.next().await.map_err(ModelServiceError::from)?;
        }
        Ok(())
    }

    /// Another model can take over only until something was said.
    async fn start(&mut self, text: &str) -> Result<(Option<Vec<u8>>, SpeechStream)> {
        loop {
            let target = self.targets.front().expect("the last one is kept");
            let models = &self.engine.0.models;
            let started = async {
                let mut stream = models.speak(target, text, &self.voice).await?;
                Ok::<_, ModelServiceError>((stream.next().await?, stream))
            };
            match started.await {
                Ok(started) => return Ok(started),
                Err(error) if self.targets.len() > 1 => {
                    tracing::warn!(%error, model = target.model, "could not speak");
                    self.targets.pop_front();
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// Speech as it is made. Dropping it ends the work.
pub struct Speech {
    sound: Sound,
    task: AbortHandle,
}

impl Speech {
    fn new(
        sound: Sound,
        errors: mpsc::Sender<Result<Vec<u8>>>,
        work: impl Future<Output = Result<()>> + Send + 'static,
    ) -> Speech {
        let task = tokio::spawn(async move {
            if let Err(error) = work.await {
                tracing::warn!(%error, "could not read aloud");
                let _ = errors.send(Err(error)).await;
            }
        });
        Speech {
            sound,
            task: task.abort_handle(),
        }
    }

    /// Samples in a second.
    pub const RATE: u32 = SPEECH_RATE;

    /// The start of a WAV file whose length is not known yet.
    pub fn wav_header() -> [u8; 44] {
        hearing::wav_header(SPEECH_RATE, u32::MAX)
    }

    /// The next 16-bit little-endian samples of one channel. `None` at the
    /// end.
    pub async fn next(&mut self) -> Option<Result<Vec<u8>>> {
        match tokio::time::timeout(SILENCE, self.sound.recv()).await {
            Ok(sound) => sound,
            // A tenth of a second.
            Err(_) => Some(Ok(vec![0; SPEECH_RATE as usize / 10 * 2])),
        }
    }
}

impl Drop for Speech {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One of the microphones that a user may have open.
struct Place(Engine, Uuid);

impl Place {
    fn take(engine: &Engine, user: Uuid) -> Result<Place> {
        let mut all = engine.0.listening.lock().expect("not poisoned");
        let count = all.entry(user).or_default();
        if *count >= MAX_LISTENING {
            return Err(CoreError::Invalid(
                "you are already speaking in several places; stop one first".into(),
            ));
        }
        *count += 1;
        Ok(Place(engine.clone(), user))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut all = self.0.0.listening.lock().expect("not poisoned");
        if let Some(count) = all.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                all.remove(&self.1);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Heard {
    /// What is being said, so far. The next one replaces it.
    Partial(String),
    /// What was said up to a pause. It will not change.
    Final(String),
    /// Everything, once `end` was called.
    Done(String),
}

struct Job {
    is_final: bool,
    text: Pin<Box<dyn Future<Output = Result<String>> + Send>>,
}

/// Writes down speech while it is being said. Most models hear only whole
/// recordings, so what is being said is transcribed again and again as it
/// grows, one request at a time.
pub struct Listening {
    engine: Engine,
    actor: Actor,
    targets: Vec<Target>,
    sound: Utterances,
    /// Half of a sample.
    odd: Option<u8>,
    /// How much of what is being said was transcribed last.
    looked_at: usize,
    job: Option<Job>,
    said: Vec<String>,
    ended: bool,
    _place: Place,
}

impl Listening {
    /// Samples in a second that [`push`](Self::push) wants.
    pub const RATE: usize = RATE;

    /// Adds 16-bit little-endian samples of one channel.
    pub fn push(&mut self, bytes: &[u8]) -> Result<()> {
        if self.ended {
            return Ok(());
        }
        let bytes: Vec<u8> = self
            .odd
            .take()
            .into_iter()
            .chain(bytes.iter().copied())
            .collect();
        let (pairs, rest) = bytes.as_chunks::<2>();
        self.odd = rest.first().copied();
        let samples: Vec<i16> = pairs.iter().map(|p| i16::from_le_bytes(*p)).collect();
        self.sound.push(&samples);
        match self.sound.waiting() > MAX_WAITING {
            true => Err(CoreError::Invalid(
                "the transcription model is too slow to keep up".into(),
            )),
            false => Ok(()),
        }
    }

    /// Nothing more will be said.
    pub fn end(&mut self) {
        self.sound.end();
        self.ended = true;
    }

    fn start(&mut self, is_final: bool, samples: Vec<i16>) {
        let (engine, actor, targets) = (self.engine.clone(), self.actor, self.targets.clone());
        self.job = Some(Job {
            is_final,
            text: Box::pin(engine.write_down(actor, targets, samples)),
        });
    }

    /// Waits for news, and forever if there cannot be any before `push` or
    /// `end`. Safe to cancel, and should be called again after both.
    pub async fn next(&mut self) -> Result<Heard> {
        loop {
            if self.job.as_ref().is_none_or(|job| !job.is_final) {
                // What was said matters more than a look at it half-way.
                if let Some(samples) = self.sound.next() {
                    self.looked_at = 0;
                    self.start(true, samples);
                } else if self.job.is_none()
                    && let Some(samples) = self.sound.current()
                    && samples.len() >= self.looked_at + STEP
                {
                    self.looked_at = samples.len();
                    let samples = samples.to_vec();
                    self.start(false, samples);
                }
            }
            let Some(job) = &mut self.job else {
                if self.ended {
                    return Ok(Heard::Done(self.said.join(" ")));
                }
                return std::future::pending().await;
            };
            let text = (&mut job.text).await;
            let is_final = job.is_final;
            self.job = None;
            let text = match text {
                Ok(text) => text,
                Err(error) if is_final => return Err(error),
                // Only a look at it half-way; there will be another.
                Err(_) => continue,
            };
            if text.is_empty() {
                continue;
            }
            if is_final {
                self.said.push(text.clone());
                return Ok(Heard::Final(text));
            }
            return Ok(Heard::Partial(text));
        }
    }
}
