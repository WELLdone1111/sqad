//! Bounded delegation. The coordinator supplies text only. The owner selects
//! the participants, the order, their permissions and the number of calls.
use crate::{
    json::{self, Json},
    model::Task,
    store::{AppState, SharedState},
};
use std::{sync::mpsc, time::Duration};

pub fn validate(crew: &[String], roles: &[String], write: bool) -> Result<(), String> {
    if !(2..=8).contains(&crew.len()) || roles.len() != crew.len() || roles[0] != "lead" {
        return Err("Select a coordinator and 1 to 7 teammates".into());
    }
    let mut previous = 0;
    for (i, id) in crew.iter().enumerate().skip(1) {
        let order = match roles[i].as_str() {
            "plan" => 1,
            "build" => 2,
            "review" => 3,
            _ => return Err("Invalid role".into()),
        };
        if order < previous || crew[..i].contains(id) {
            return Err("Check team order and duplicate agents".into());
        }
        previous = order;
    }
    if write != roles.iter().any(|r| r == "build") {
        return Err("Check implementation permissions".into());
    }
    Ok(())
}
pub fn instruction(task: &Task) -> String {
    let rows = task
        .crew
        .iter()
        .zip(&task.flow)
        .skip(1)
        .map(|(id, role)| Json::obj(vec![("id", Json::str(id)), ("role", Json::str(role))]))
        .collect();
    format!("You coordinate this task. Inspect the project read-only. Assign one specific part of the owner's goal to each listed agent in order. Plan and review are read-only. Only build roles may edit. Keep assignments distinct. Respond only with JSON in this format: {{\"assignments\":[{{\"id\":\"agent id\",\"task\":\"specific instruction, max 500 characters\"}}]}}. Team: {}",Json::Arr(rows).to_string_compact())
}
fn parse_assignments(text: &str, team: &[String]) -> Result<Vec<String>, String> {
    let body = text.trim();
    let body = body
        .strip_prefix("\u{60}\u{60}\u{60}json")
        .or_else(|| body.strip_prefix("\u{60}\u{60}\u{60}"))
        .and_then(|s| s.strip_suffix("\u{60}\u{60}\u{60}"))
        .unwrap_or(body);
    let err = "Coordinator returned invalid assignments. No further steps started.";
    let data = json::parse(body.trim()).map_err(|_| err)?;
    let rows = data.get("assignments").and_then(Json::as_arr).ok_or(err)?;
    if rows.len() != team.len() {
        return Err(err.into());
    }
    rows.iter()
        .zip(team)
        .map(|(row, id)| {
            let task = row.get_str("task").ok_or(err)?;
            if row.get_str("id").as_ref() != Some(id)
                || task.trim().is_empty()
                || task.chars().count() > 500
            {
                return Err(err.into());
            }
            Ok(task.trim().to_owned())
        })
        .collect()
}
pub fn distribute(st: &mut AppState, task: &Task, answer: &str) -> Result<String, String> {
    let rows = parse_assignments(answer, &task.crew[1..])?;
    let t = st
        .tasks
        .iter_mut()
        .find(|t| t.id == task.id)
        .ok_or("Task missing")?;
    for (step, title) in t.plans.iter_mut().skip(1).zip(&rows) {
        step.title = title.clone()
    }
    Ok(task
        .crew
        .iter()
        .skip(1)
        .zip(rows)
        .map(|(id, title)| format!("@{id} · {title}"))
        .collect::<Vec<_>>()
        .join("\n"))
}

pub struct Approval {
    key: String,
    task: u32,
    stage: usize,
    tx: mpsc::Sender<bool>,
}
impl Approval {
    pub fn description(&self, st: &AppState) -> Option<String> {
        let task = st.tasks.iter().find(|t| t.id == self.task)?;
        Some(format!(
            "@{} · {}",
            task.crew.get(self.stage)?,
            task.plans.get(self.stage)?.title
        ))
    }
    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("key", Json::str(&self.key)),
            ("task", Json::u32(self.task)),
            ("stage", Json::u32(self.stage as u32)),
        ])
    }
}
impl AppState {
    pub fn decision(&mut self, data: &Json) -> Result<Json, String> {
        let approve = data.get_bool("approve").ok_or("Choose a decision")?;
        let pending = self.approval.as_ref().ok_or("No decision pending")?;
        if data.get_str("key").as_ref() != Some(&pending.key)
            || self.active_job != Some(pending.task)
        {
            return Err("This request has expired".into());
        }
        if approve {
            let task = self
                .tasks
                .iter()
                .find(|t| t.id == pending.task)
                .ok_or("Task missing")?;
            let remaining = &task.crew[pending.stage..];
            if remaining.iter().any(|id| self.chat_pending.contains(id)) {
                return Err("Wait for the team to finish replying".into());
            }
            if remaining.iter().any(|id| {
                !self
                    .agents
                    .iter()
                    .any(|a| &a.id == id && a.status == "idle")
            }) {
                return Err("An assigned agent is unavailable. Wait or stop this task.".into());
            }
        }
        let note = data.get_str("note").unwrap_or_default();
        if note.len() > 1600 {
            return Err("Shorten the instruction".into());
        }
        let pending = self.approval.take().unwrap();
        if approve && !note.trim().is_empty() {
            self.ops.notes.insert(pending.task, note.clone());
        }
        let owner = self.config.owner_label().to_owned();
        self.push_chat(
            owner,
            "all",
            Some(pending.task),
            format!(
                "{} · step {} {}",
                if approve { "Approved" } else { "Stopped" },
                pending.stage + 1,
                note
            ),
            true,
            "decision",
        );
        self.broadcast();
        pending
            .tx
            .send(approve)
            .map_err(|_| "This stage has ended")?;
        Ok(Json::Bool(true))
    }
}
pub fn wait(shared: &SharedState, task: &Task, index: usize) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let key = crate::http::random_session().map_err(|_| "Could not request approval")?;
    {
        let mut st = shared.lock().unwrap();
        if st.active_job != Some(task.id) || st.approval.is_some() {
            return Err("Task changed".into());
        }
        st.release_task(task.id, false);
        let t = st
            .tasks
            .iter_mut()
            .find(|t| t.id == task.id)
            .ok_or("Unknown task")?;
        t.plans[index].status = "waiting".into();
        let description = t.plans[index].title.clone();
        let from = if task.flow.is_empty() {
            "sqad"
        } else {
            &task.crew[0]
        };
        let owner = st.config.owner_label().to_owned();
        st.push_chat(
            from,
            owner,
            Some(task.id),
            format!(
                "Approval required · @{} · {}",
                task.crew[index], description
            ),
            false,
            "decision",
        );
        st.event(task.id, &task.crew[index], "waiting", &description);
        st.save()?;
        st.approval = Some(Approval {
            key,
            task: task.id,
            stage: index,
            tx,
        });
        st.broadcast();
    }
    crate::operations::notify(shared);
    match rx.recv_timeout(Duration::from_secs(16 * 3600)) {
        Ok(true) => Ok(()),
        Ok(false) => Err("Stopped by the owner before the next step.".into()),
        Err(_) => Err("Approval timed out. Remaining steps stopped.".into()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn assignments_cannot_add_agents_or_write_access() {
        let ids = vec!["a".into(), "b".into()];
        let roles = vec!["lead".into(), "review".into()];
        assert!(validate(&ids, &roles, false).is_ok());
        assert!(validate(&ids, &roles, true).is_err());
        assert!(validate(&["a".into(), "a".into()], &roles, false).is_err());
        assert!(parse_assignments(
            r#"{"assignments":[{"id":"b","task":"Inspect UI"}]}"#,
            &ids[1..]
        )
        .is_ok());
        assert!(
            parse_assignments(r#"{"assignments":[{"id":"a","task":"Wrong"}]}"#, &ids[1..]).is_err()
        );
        assert!(parse_assignments("No plan", &ids).is_err());
    }
}
