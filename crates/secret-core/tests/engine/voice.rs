//! Speaking with the assistant.

use secret_core::{Heard, Listening, Speech};
use secret_tools::NewWord;

use super::execution::call;
use super::*;

/// The pretend speech model makes one sample of each character.
async fn text_said(mut speech: Speech) -> String {
    let mut bytes = Vec::new();
    while let Some(sound) = speech.next().await {
        bytes.extend(sound.unwrap());
    }
    let samples = bytes.chunks(2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    String::from_utf16(&samples.collect::<Vec<_>>()).unwrap()
}

/// Something loud, or nothing, for so many milliseconds.
fn sound(ms: usize, loud: bool) -> Vec<u8> {
    let sample = |i: usize| match (loud, i % 16 < 8) {
        (false, _) => 0i16,
        (true, true) => 5000,
        (true, false) => -5000,
    };
    let samples = (0..Listening::RATE * ms / 1000).map(sample);
    samples.flat_map(i16::to_le_bytes).collect()
}

fn word(word: &str, say: Option<&str>, heard: &[&str]) -> NewWord {
    NewWord {
        word: word.into(),
        say: say.map(Into::into),
        heard: heard.iter().map(|h| (*h).into()).collect(),
        by_agent: false,
    }
}

#[tokio::test]
async fn the_assistant_learns_words_but_asks_before_changing_what_is_heard() {
    let w = World::new(&["caller"], Some(4)).await;
    let say = call("save_word", json!({ "word": "Nguyen", "say": "win" }));
    assert!(w.result(&w.bob, &say).await.contains("Saved: Nguyen"));
    let heard = call(
        "save_word",
        json!({ "word": "nguyen", "say": "win", "heard": ["new yen"] }),
    );
    let run = w.ask(&w.bob, &heard).await;
    w.reaches(&w.bob, &run, "waiting").await;
    let asked = w.engine.approvals(&w.bob).await.unwrap().remove(0);
    assert!(asked.reason.contains("\"new yen\""), "{}", asked.reason);
    assert!(
        w.engine.dictionary(&w.bob).await.unwrap()[0]
            .heard
            .is_empty()
    );
    w.engine.stop(&w.bob, run.run_id.unwrap()).await.unwrap();

    // It is only in this user's dictionary.
    let list = call("list_words", json!({}));
    assert!(w.result(&w.bob, &list).await.contains("Nguyen, said as"));
    assert!(w.result(&w.ann, &list).await.contains("is empty"));

    for bad in [
        word("...", None, &[]),
        word("a\u{0}b", None, &[]),
        word("Ngo", None, &["NGUYEN"]),
        word("Ngo", None, &["no"]),
        word(&"x".repeat(101), None, &[]),
    ] {
        assert!(w.engine.save_word(&w.bob, bad).await.is_err());
    }
    let delete = call("delete_word", json!({ "word": "NGUYEN" }));
    assert!(w.result(&w.bob, &delete).await.contains("Deleted"));
    assert!(w.engine.delete_word(&w.bob, "Nguyen").await.is_err());
}

#[tokio::test]
async fn answers_are_read_aloud_as_they_are_written() {
    let w = World::new(&["echo"], Some(4)).await;
    let run = w.ask(&w.bob, "x").await;
    let id = run.run_id.unwrap();
    assert!(
        w.engine.speak_run(&w.bob, id).await.is_err(),
        "no model yet"
    );
    w.assign(Role::Speech, &["broken", "tts-wav"]).await;
    let new = word("Kubernetes", Some("koober netties"), &[]);
    w.engine.save_word(&w.bob, new).await.unwrap();
    w.set("voice.speaker", json!("alloy")).await;
    w.set("voice.style", json!("Warm and lively")).await;

    let text = "Is **Kubernetes** up? See `kubectl`.\n```\ncode\n```\nIt is";
    let run = w.ask(&w.bob, text).await;
    let id = run.run_id.unwrap();
    let said = text_said(w.engine.speak_run(&w.bob, id).await.unwrap()).await;
    // Neither its thinking nor the code.
    assert_eq!(said, "You said: Is koober netties up? See kubectl.It is");
    let styled = |r: &Value| r["voice"] == "alloy" && r["instructions"] == "Warm and lively";
    assert!(w.mock.requests().iter().any(styled));
    assert!(w.engine.speak_run(&w.ann, id).await.is_err());

    // It starts before the answer is finished.
    w.assign(Role::Chat, &["slow"]).await;
    let run = w.ask(&w.bob, "Go").await;
    let mut speech = w
        .engine
        .speak_run(&w.bob, run.run_id.unwrap())
        .await
        .unwrap();
    assert!(speech.next().await.unwrap().is_ok());
    assert_eq!(w.state(&w.bob, &run).await, "running");
    // Nobody listens any more, but the answer goes on.
    drop(speech);
    assert_eq!(w.state(&w.bob, &run).await, "running");
    w.engine.stop(&w.bob, run.run_id.unwrap()).await.unwrap();

    let said = w.engine.speak(&w.bob, "Any kubernetes.").await.unwrap();
    assert_eq!(text_said(said).await, "Any koober netties.");
    assert!(w.engine.speak(&w.bob, "```\ncode\n```").await.is_err());
}

#[tokio::test]
async fn speech_is_written_down_while_it_is_said() {
    let w = World::new(&["echo"], Some(4)).await;
    assert!(w.engine.listen(&w.bob).await.is_err(), "no model yet");
    w.assign(Role::Transcription, &["whisper"]).await;
    let new = word("Kubernetes", None, &["coober netties"]);
    w.engine.save_word(&w.bob, new).await.unwrap();

    let mut listening = w.engine.listen(&w.bob).await.unwrap();
    // Nothing is made of silence.
    listening.push(&sound(3000, false)).unwrap();
    let early = tokio::time::timeout(Duration::from_millis(200), listening.next()).await;
    assert!(early.is_err());
    // An odd number of bytes at a time.
    let first = sound(1050, true);
    listening.push(&first[..777]).unwrap();
    listening.push(&first[777..]).unwrap();
    let partial = |text: &str| Heard::Partial(text.into());
    assert_eq!(listening.next().await.unwrap(), partial("please ask"));
    listening.push(&sound(1000, true)).unwrap();
    assert_eq!(
        listening.next().await.unwrap(),
        partial("please ask Kubernetes")
    );
    // A pause ends it, and the next words come after it.
    listening.push(&sound(800, false)).unwrap();
    let whole = Heard::Final("please ask Kubernetes".into());
    assert_eq!(listening.next().await.unwrap(), whole);
    listening.push(&sound(600, true)).unwrap();
    listening.end();
    assert_eq!(
        listening.next().await.unwrap(),
        Heard::Final("please".into())
    );
    let done = Heard::Done("please ask Kubernetes please".into());
    assert_eq!(listening.next().await.unwrap(), done);
    let hints = w.mock.requests();
    assert!(
        hints.iter().all(|r| r["prompt"] == "Kubernetes."),
        "{hints:?}"
    );

    // Not without end, and a place is free again once it is closed.
    let mut open = Vec::new();
    for _ in 0..3 {
        open.push(w.engine.listen(&w.bob).await.unwrap());
    }
    assert!(w.engine.listen(&w.bob).await.is_err());
    drop(listening);
    assert!(w.engine.listen(&w.bob).await.is_ok());
}
