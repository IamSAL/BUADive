//! Conversations, read from the runs Dive keeps in memory. One run is one conversation.
use buadive_core::{AttemptOutcome, AttemptSpan, RunTrace, TraceEvent, TraceEventKind, TraceStore};
use serde_json::{Value, json};

#[derive(Debug, Clone, Default)]
struct Turn {
    id: String,
    /// Session and utterance. Speech arrives in growing pieces that share them.
    spoken: (Option<u64>, Option<u64>),
    you: String,
    dive: Option<String>,
    ok: Option<bool>,
    at: i64,
}

impl Turn {
    fn close(&mut self, dive: &str, ok: Option<bool>) {
        self.dive = Some(dive.to_owned());
        self.ok = ok;
    }
}

/// `current` is the run the next command continues, `None` after New.
pub fn list(traces: &TraceStore, current: Option<&str>, running: bool) -> Value {
    traces.with_runs(|runs| {
        let threads: Vec<Value> = runs.iter().rev().filter_map(|run| {
            let turns = turns(run);
            let last = turns.last()?;
            let open = current == Some(run.run_id.as_str());
            Some(json!({
                "id": run.run_id, "title": last.you, "count": turns.len(), "at": last.at,
                "open": open, "running": open && running,
            }))
        }).collect();
        json!({ "threads": threads })
    })
}

pub fn one(traces: &TraceStore, id: &str) -> Option<Value> {
    traces.with_runs(|runs| runs.iter().find(|run| run.run_id == id).map(thread))
}

pub fn empty() -> Value {
    json!({ "id": null, "turns": [] })
}

fn thread(run: &RunTrace) -> Value {
    let turns: Vec<Value> = turns(run).into_iter()
        .map(|t| json!({ "id": t.id, "you": t.you, "dive": t.dive, "ok": t.ok, "at": t.at })).collect();
    json!({ "id": run.run_id, "turns": turns })
}

/// Every command in a run opens an attempt, and the attempt's note is Dive's final answer to it.
/// A command that changes or interrupts a working one gets no attempt of its own, so those are
/// followed through the status events the harness writes about them.
fn turns(run: &RunTrace) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    let mut now = 0;
    let mut paused: Vec<usize> = Vec::new();
    let all = &run.metrics.attempts;
    let mut attempts = all.iter();
    let by_id = |id: u64| all.iter().find(|a| a.attempt_id == id);
    // Of a long run only the newest events are left, so its first ones can belong to an attempt whose start is gone.
    let mut attempt = match run.events.iter().find(|ev| starts_attempt(ev)) {
        _ if run.dropped_events == 0 => None,
        Some(first) => started(first).and_then(|id| by_id(id - 1)),
        None => all.last(),
    };
    let mut result = None;
    for ev in &run.events {
        match ev.kind {
            _ if starts_attempt(ev) => {
                if let Some(turn) = turns.get_mut(now) { finish(turn, attempt, result.take()); }
                abandon(&mut turns, &mut paused);
                attempt = started(ev).map_or_else(|| attempts.next(), by_id);
            }
            TraceEventKind::RunCompleted => result = Some((ev.content.as_str(), true)),
            TraceEventKind::RunCancelled => result = Some(("Stopped.", false)),
            TraceEventKind::UserUtterance => {
                let spoken = ev.correlation.as_ref().map_or((None, None), |c| (c.session_id, c.utterance_id));
                if let Some(turn) = turns.get_mut(now).filter(|t| spoken.0.is_some() && t.spoken == spoken) {
                    turn.you = ev.content.clone();
                    (turn.dive, turn.ok) = (None, None);
                    continue;
                }
                if let Some(turn) = turns.get_mut(now).filter(|t| t.dive.is_none()) {
                    turn.close("Changed by your next command.", None);
                }
                turns.push(Turn {
                    id: ev.id.clone(), spoken, you: ev.content.clone(),
                    at: ev.timestamp.timestamp_millis(), ..Default::default()
                });
                now = turns.len() - 1;
            }
            TraceEventKind::StatusUpdate if !turns.is_empty() => match ev.title.as_str() {
                "Paused task" => {
                    turns[now].close("Paused for your next command.", None);
                    paused.push(now);
                    // The harness forgets the oldest one too.
                    if paused.len() > 2 { turns[paused.remove(0)].close("Changed by your next command.", None); }
                }
                "Interruption completed" => turns[now].close(&ev.content, Some(true)),
                "Retired completed navigation" => turns[now].close("Done.", Some(true)),
                "Retired completed paused navigation" => if let Some(i) = paused.pop() { turns[i].close("Done.", Some(true)); },
                "Resuming task" => if let Some(i) = paused.pop() {
                    now = i;
                    (turns[i].dive, turns[i].ok) = (None, None);
                },
                "Discarded current task" => turns[now].close("Stopped.", Some(false)),
                "Discarded paused task" => if !paused.is_empty() {
                    let at = paused.iter().rposition(|&i| turns[i].you == ev.content).unwrap_or(paused.len() - 1);
                    turns[paused.remove(at)].close("Stopped.", Some(false));
                },
                "Needs Input" => result = Some((ev.content.as_str(), false)),
                "Ready" => { result.get_or_insert(("Something went wrong. Try again.", false)); }
                _ => {}
            },
            _ => {}
        }
    }
    if turns.get_mut(now).is_some_and(|turn| finish(turn, attempt, result)) { abandon(&mut turns, &mut paused); }
    turns
}

/// A run that ends takes its paused tasks with it.
fn abandon(turns: &mut [Turn], paused: &mut Vec<usize>) {
    for i in paused.drain(..) { turns[i].close("Stopped.", Some(false)); }
}

fn starts_attempt(ev: &TraceEvent) -> bool {
    ev.kind == TraceEventKind::RunStarted
        || ev.kind == TraceEventKind::WordSteer && ev.title.starts_with("Live continuation")
}

fn started(ev: &TraceEvent) -> Option<u64> {
    ev.correlation.as_ref()?.attempt_id
}

/// `false` while Dive is still working on it. `result` is what the run itself reported.
fn finish(turn: &mut Turn, attempt: Option<&AttemptSpan>, result: Option<(&str, bool)>) -> bool {
    let Some(attempt) = attempt.filter(|a| a.outcome != AttemptOutcome::InProgress) else { return false };
    let ok = attempt.outcome == AttemptOutcome::Completed;
    let note = attempt.note.as_deref().unwrap_or_default().trim();
    // The harness closes this attempt early, then carries on with the words it has.
    if attempt.outcome == AttemptOutcome::Incomplete && note.starts_with("speech stream") {
        let Some((dive, ok)) = result else { return false };
        turn.close(dive, Some(ok));
        return true;
    }
    turn.close(match attempt.outcome {
        AttemptOutcome::Cancelled => "Stopped.",
        // The note says how the run broke off, not what the user should know.
        AttemptOutcome::Incomplete => "Something went wrong. Try again.",
        _ if note.contains("denied in Confirm dialog") => "You didn't allow this, so Dive stopped.",
        _ if !note.is_empty() => note,
        _ if ok => "Done.",
        _ => "Dive couldn't finish this. Try again.",
    }, Some(ok));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use buadive_core::CorrelationIds;

    struct Script(RunTrace);

    impl Script {
        fn new() -> Self { Self(RunTrace::new("goal is overwritten", "test", "model", "low")) }

        fn event(&mut self, kind: TraceEventKind, title: &str, content: &str) -> &mut Self {
            self.0.events.push(TraceEvent::new(0, kind, title, content));
            self
        }

        fn said(&mut self, session: u64, text: &str) -> &mut Self {
            self.0.events.push(TraceEvent::new(0, TraceEventKind::UserUtterance, "You", text).with_correlation(
                CorrelationIds { session_id: Some(session), utterance_id: Some(session), ..Default::default() }));
            self
        }

        fn start(&mut self, session: u64, text: &str) -> &mut Self {
            self.0.metrics.attempts.push(AttemptSpan::default());
            self.event(TraceEventKind::RunStarted, "Started", text).said(session, text)
        }

        fn end(&mut self, outcome: AttemptOutcome, note: &str) -> &mut Self {
            let attempt = self.0.metrics.attempts.last_mut().unwrap();
            (attempt.outcome, attempt.note) = (outcome, Some(note.into()));
            self
        }

        fn status(&mut self, title: &str, content: &str) -> &mut Self {
            self.event(TraceEventKind::StatusUpdate, title, content)
        }

        fn read(&self) -> Vec<(String, Option<String>, Option<bool>)> {
            turns(&self.0).into_iter().map(|t| (t.you, t.dive, t.ok)).collect()
        }
    }

    fn turn(you: &str, dive: &str, ok: Option<bool>) -> (String, Option<String>, Option<bool>) {
        (you.into(), Some(dive.into()), ok)
    }

    #[test]
    fn earlier_answers_survive_the_next_command() {
        let mut s = Script::new();
        s.start(1, "Open my calendar").end(AttemptOutcome::Completed, "Your calendar is open.")
            .start(2, "Email the manager").end(AttemptOutcome::Failed, "Which manager?")
            .start(3, "The one in Sales").end(AttemptOutcome::Cancelled, "Cancelled by user.")
            .start(4, "Try again").end(AttemptOutcome::Incomplete, "run exited with open attempt span")
            .start(5, "Send it").end(AttemptOutcome::Blocked, "Blocked consequential action 'click' — denied in Confirm dialog.")
            .start(6, "Open Chrome");
        assert_eq!(s.read(), [
            turn("Open my calendar", "Your calendar is open.", Some(true)),
            turn("Email the manager", "Which manager?", Some(false)),
            turn("The one in Sales", "Stopped.", Some(false)),
            turn("Try again", "Something went wrong. Try again.", Some(false)),
            turn("Send it", "You didn't allow this, so Dive stopped.", Some(false)),
            ("Open Chrome".into(), None, None),
        ]);
    }

    #[test]
    fn growing_speech_is_one_turn_even_when_the_first_words_already_ran() {
        let mut s = Script::new();
        s.start(1, "open chrome").said(1, "open chrome and go").end(AttemptOutcome::Completed, "Chrome is open.");
        let id = turns(&s.0)[0].id.clone();
        s.0.metrics.attempts.push(AttemptSpan::default());
        s.event(TraceEventKind::WordSteer, "Live continuation (6 words)", "").said(1, "open chrome and go to YouTube");
        assert_eq!(s.read(), [("open chrome and go to YouTube".into(), None, None)]);
        s.end(AttemptOutcome::Completed, "YouTube is open.");
        assert_eq!(s.read(), [turn("open chrome and go to YouTube", "YouTube is open.", Some(true))]);
        assert_eq!(turns(&s.0)[0].id, id);
    }

    #[test]
    fn a_command_sent_while_working_changes_the_first_one() {
        let mut s = Script::new();
        s.start(1, "Draw a house").event(TraceEventKind::WordSteer, "Final Utterance Steer (6 words)", "merged")
            .said(2, "make it blue").end(AttemptOutcome::Completed, "The house is blue.");
        assert_eq!(s.read(), [
            turn("Draw a house", "Changed by your next command.", None),
            turn("make it blue", "The house is blue.", Some(true)),
        ]);
    }

    #[test]
    fn an_interrupted_task_gets_its_own_answer_after_it_resumes() {
        let mut s = Script::new();
        s.start(1, "Rename my photos").status("Paused task", "Rename my photos").status("New active task", "Open mail").said(2, "Open mail");
        assert_eq!(s.read(), [turn("Rename my photos", "Paused for your next command.", None), ("Open mail".into(), None, None)]);
        s.status("Interruption completed", "Mail is open.").status("Resuming task", "Rename my photos");
        assert_eq!(s.read(), [("Rename my photos".into(), None, None), turn("Open mail", "Mail is open.", Some(true))]);
        s.end(AttemptOutcome::Completed, "Renamed 12 photos.").start(3, "Thanks, now close Finder");
        assert_eq!(s.read(), [
            turn("Rename my photos", "Renamed 12 photos.", Some(true)),
            turn("Open mail", "Mail is open.", Some(true)),
            ("Thanks, now close Finder".into(), None, None),
        ]);
    }

    #[test]
    fn a_paused_task_ends_with_the_run() {
        let mut s = Script::new();
        s.start(1, "Rename my photos").status("Paused task", "Rename my photos").status("New active task", "Open mail").said(2, "Open mail")
            .end(AttemptOutcome::Cancelled, "Cancelled by user.");
        let stopped = [turn("Rename my photos", "Stopped.", Some(false)), turn("Open mail", "Stopped.", Some(false))];
        assert_eq!(s.read(), stopped);
        s.start(3, "Open Chrome");
        assert_eq!(s.read()[..2], stopped);
    }

    #[test]
    fn speech_that_broke_off_is_answered_by_what_dive_did_about_it() {
        let mut s = Script::new();
        s.start(1, "Open my calendar and").end(AttemptOutcome::Incomplete, "speech stream ended without final transcript")
            .status("Lost speech stream", "");
        assert_eq!(s.read(), [("Open my calendar and".into(), None, None)], "Dive is still working on it");
        s.event(TraceEventKind::RunCompleted, "Done", "Your calendar is open.").status("Ready", "");
        let answered = turn("Open my calendar and", "Your calendar is open.", Some(true));
        assert_eq!(s.read(), [answered.clone()]);
        s.start(2, "Open mail").end(AttemptOutcome::Incomplete, "speech stream timed out on empty plan").status("Ready", "");
        assert_eq!(s.read(), [answered, turn("Open mail", "Something went wrong. Try again.", Some(false))]);
    }

    /// Dive keeps only the newest events of a long conversation, but all its answers.
    #[test]
    fn answers_stay_with_their_questions_after_old_events_are_dropped() {
        let ask = |traces: &TraceStore, id: &str, n: usize, steps: usize| {
            let attempt = traces.start_attempt(id, CorrelationIds::default());
            traces.push_event(id, TraceEvent::new(0, TraceEventKind::RunStarted, "Started", "").with_correlation(
                CorrelationIds { attempt_id: Some(attempt), ..Default::default() }));
            traces.push_event(id, TraceEvent::new(0, TraceEventKind::UserUtterance, "You", format!("Question {n}")));
            for _ in 0..steps { traces.push_event(id, TraceEvent::new(0, TraceEventKind::ToolResult, "Clicked", "")); }
            traces.finish_attempt(id, attempt, AttemptOutcome::Completed, 0, Some(format!("Answer {n}")));
        };
        // One more step each time moves the cut from before a start, to between it and its question, to after both.
        for extra in 0..4 {
            let traces = TraceStore::new();
            let id = traces.start_run(Script::new().0);
            for n in 1..=10 { ask(&traces, &id, n, 98); }
            for _ in 0..extra { traces.push_event(&id, TraceEvent::new(0, TraceEventKind::ToolResult, "Clicked", "")); }
            let shown = one(&traces, &id).unwrap();
            let shown = shown["turns"].as_array().unwrap();
            assert!((5..=6).contains(&shown.len()), "{shown:?}");
            for turn in shown {
                assert_eq!(turn["dive"], turn["you"].as_str().unwrap().replace("Question", "Answer"), "cut at {extra}");
            }
            assert_eq!(shown.last().unwrap()["you"], "Question 10");
        }
    }

    #[test]
    fn threads_are_newest_first_and_only_the_current_one_is_open() {
        let traces = TraceStore::new();
        let mut first = Script::new();
        first.start(1, "Open my calendar").end(AttemptOutcome::Completed, "Your calendar is open.");
        let mut second = Script::new();
        second.start(2, "Open mail").end(AttemptOutcome::Completed, "Mail is open.").start(3, "Open Chrome");
        let (a, b) = (traces.start_run(first.0), traces.start_run(second.0));
        traces.start_run(Script::new().0);

        let shown = list(&traces, Some(&b), true);
        let threads = shown["threads"].as_array().unwrap();
        assert_eq!(threads.len(), 2, "a run nobody spoke in is not a conversation");
        assert_eq!((&threads[0]["id"], &threads[0]["title"], &threads[0]["count"]), (&json!(b), &json!("Open Chrome"), &json!(2)));
        assert_eq!((&threads[0]["open"], &threads[0]["running"]), (&json!(true), &json!(true)));
        assert_eq!((&threads[1]["id"], &threads[1]["open"], &threads[1]["running"]), (&json!(a), &json!(false), &json!(false)));
        assert!(threads[1]["at"].as_i64().unwrap() > 1_600_000_000_000);

        let one = one(&traces, &a).unwrap();
        assert_eq!(one["turns"][0]["dive"], "Your calendar is open.");
        assert!(super::one(&traces, "missing").is_none());
        assert!(list(&traces, None, false)["threads"].as_array().unwrap().iter().all(|t| t["open"] == false));
    }
}
