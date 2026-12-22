//! Messages that are sent at certain times.

use super::*;
use secret_db::schedules::Schedule;
use secret_tools::{NewSchedule, When};
use time::OffsetDateTime;

fn daily(name: &str) -> NewSchedule {
    NewSchedule {
        id: None,
        name: name.into(),
        when: When::Cron("0 9 * * *".into()),
        time_zone: "Europe/Berlin".into(),
        text: "What is new?".into(),
        answer: true,
        profile_id: None,
        model_id: None,
        chat_id: None,
        run_missed: true,
        overlap: "skip".into(),
        enabled: true,
    }
}

impl World {
    /// Pretends that it was due this long ago.
    async fn make_due(&self, s: &Schedule, minutes: i64) {
        let mut tx = secret_db::begin_system(&self.db.app).await.unwrap();
        sqlx::query(
            "UPDATE schedules SET next_at = now() - make_interval(mins => $2::int) WHERE id = $1",
        )
        .bind(s.id)
        .bind(minutes as i32)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        // Saving anything makes it look again.
        let mut other = daily("other");
        other.enabled = false;
        self.engine.save_schedule(&self.ann, other).await.unwrap();
    }

    async fn states(&self, s: &Schedule, count: usize) -> Vec<String> {
        wait(async || {
            let runs = self.engine.schedule_runs(&self.bob, s.id, 10).await;
            runs.unwrap().len() == count
        })
        .await;
        let runs = self.engine.schedule_runs(&self.bob, s.id, 10).await;
        runs.unwrap().into_iter().map(|r| r.state).collect()
    }
}

#[tokio::test]
async fn schedules_start_chats_once_for_each_time() {
    let w = World::new(&["echo", "gated"], Some(4)).await;
    let bob = &w.bob;
    let s = w.engine.save_schedule(bob, daily("News")).await.unwrap();
    assert!(s.next_at.unwrap() > OffsetDateTime::now_utc());
    w.make_due(&s, 1).await;
    assert_eq!(w.states(&s, 1).await, ["started"]);
    let run = w
        .engine
        .schedule_runs(bob, s.id, 10)
        .await
        .unwrap()
        .remove(0);
    let chat = w.engine.chat_detail(bob, run.chat_id.unwrap()).await;
    let chat = chat.unwrap();
    assert_eq!(chat.chat().title, "News");
    assert_eq!(chat.visible()[0].body, "What is new?");
    wait(async || {
        let chat = w.engine.chat_detail(bob, run.chat_id.unwrap()).await;
        chat.unwrap().visible().last().unwrap().status == "complete"
    })
    .await;
    let after = w.engine.schedule(bob, s.id).await.unwrap();
    assert!(after.next_at.unwrap() > OffsetDateTime::now_utc());

    // Missed by days: once, or not at all.
    w.make_due(&s, 5000).await;
    assert_eq!(w.states(&s, 2).await, ["started", "started"]);
    let strict = NewSchedule {
        id: Some(s.id),
        run_missed: false,
        ..daily("News")
    };
    w.engine.save_schedule(bob, strict).await.unwrap();
    w.make_due(&s, 5000).await;
    assert_eq!(w.states(&s, 3).await[0], "skipped");

    // It is nobody else's.
    assert!(w.engine.run_schedule(&w.ann, s.id).await.is_err());
    let mut theirs = daily("Taken over");
    theirs.id = Some(s.id);
    assert!(w.engine.save_schedule(&w.ann, theirs).await.is_err());
}

#[tokio::test]
async fn schedules_respect_what_is_still_going_on() {
    let w = World::new(&["gated"], Some(4)).await;
    let bob = &w.bob;
    let s = w.engine.save_schedule(bob, daily("Slow")).await.unwrap();
    let first = w.engine.run_schedule(bob, s.id).await.unwrap();
    w.reaches(bob, &first, "running").await;
    w.make_due(&s, 1).await;
    assert_eq!(w.states(&s, 2).await, ["skipped", "started"]);

    // Waiting for it instead.
    let patient = NewSchedule {
        id: Some(s.id),
        overlap: "wait".into(),
        ..daily("Slow")
    };
    w.engine.save_schedule(bob, patient).await.unwrap();
    w.make_due(&s, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.states(&s, 2).await.len(), 2);
    w.engine.stop(bob, first.run_id.unwrap()).await.unwrap();
    w.reaches(bob, &first, "stopped").await;
    w.make_due(&s, 1).await;
    assert_eq!(w.states(&s, 3).await[0], "started");
}

#[tokio::test]
async fn a_reminder_goes_on_in_its_chat_without_an_answer() {
    let w = World::new(&["echo"], Some(4)).await;
    let bob = &w.bob;
    let chat = w.ask(bob, "hello").await;
    w.reaches(bob, &chat, "complete").await;
    let requests = w.mock.requests().len();
    let once = NewSchedule {
        when: When::Once(OffsetDateTime::now_utc() + Duration::from_secs(1)),
        chat_id: Some(chat.chat_id),
        answer: false,
        text: "Call Zoe".into(),
        ..daily("Zoe")
    };
    let s = w.engine.save_schedule(bob, once).await.unwrap();
    assert_eq!(w.states(&s, 1).await, ["started"]);
    let detail = w.detail(bob, &chat).await;
    assert_eq!(detail.visible().last().unwrap().body, "Call Zoe");
    assert_eq!(w.mock.requests().len(), requests, "no answer was asked for");
    let over = w.engine.schedule(bob, s.id).await.unwrap();
    assert!(!over.enabled && over.next_at.is_none());

    // The chat goes on as usual.
    let next = w.reply(bob, &chat, "done").await;
    w.reaches(bob, &next, "complete").await;
    let past = NewSchedule {
        when: When::Once(OffsetDateTime::now_utc() - Duration::from_secs(60)),
        ..daily("Past")
    };
    assert!(w.engine.save_schedule(bob, past).await.is_err());
}
