use super::*;
use crate::forms::Secret;

const MAX_FIELDS: usize = 8;

#[derive(Default)]
pub(super) struct Login {
    // Keep the watermark after submission so a repeated event cannot reopen the round.
    last_round: Option<u64>,
    prompt: Option<Prompt>,
}

pub(crate) struct Prompt {
    pub round: u64,
    pub title: String,
    pub instructions: String,
    pub fields: Vec<(String, Secret)>,
}

impl Tab {
    fn interactive_login(&mut self) -> Option<&mut Login> {
        if self.protocol == Some(Protocol::Ssh) && self.can_authenticate() {
            self.interactive.as_mut()
        } else {
            None
        }
    }

    pub(super) fn clear_interactive_prompt(&mut self) {
        if let Some(login) = &mut self.interactive {
            login.prompt = None;
        }
    }
}

impl Workspace {
    pub fn connect_interactive(&mut self) {
        self.open_ssh(SshLogin::Interactive);
    }

    pub fn connect_agent(&mut self) {
        self.open_ssh(SshLogin::Agent);
    }

    fn open_ssh(&mut self, login: SshLogin) {
        if !self.offline
            && let Some(profile) = self
                .profile()
                .filter(|p| p.protocol == Protocol::Ssh)
                .cloned()
        {
            self.open_with_mode(Some(profile), login);
        }
    }

    pub(super) fn receive_interactive(
        &mut self,
        pane: PaneId,
        round: u64,
        title: String,
        instructions: String,
        fields: Vec<String>,
    ) {
        if fields.len() > MAX_FIELDS
            || self.offline
            || self.challenges.iter().any(|c| c.pane() == pane)
        {
            return;
        }
        let Some(login) = self.tab_mut(pane).and_then(Tab::interactive_login) else {
            return;
        };
        if login.last_round.is_some_and(|last| round <= last) {
            return;
        }
        login.last_round = Some(round);
        login.prompt = Some(Prompt {
            round,
            title,
            instructions,
            fields: fields
                .into_iter()
                .map(|label| (label, Secret::default()))
                .collect(),
        });
    }

    pub fn active_interactive(&self) -> Option<(PaneId, u64)> {
        let tab = self.active_tab()?;
        if self.offline || tab.protocol != Some(Protocol::Ssh) || !tab.can_authenticate() {
            return None;
        }
        let prompt = tab.interactive.as_ref()?.prompt.as_ref()?;
        Some((tab.id, prompt.round))
    }

    fn interactive_for(&mut self, pane: PaneId, round: u64) -> Option<&mut Login> {
        if self.active_interactive() != Some((pane, round))
            || self.challenges.iter().any(|c| c.pane() == pane)
        {
            return None;
        }
        self.tab_mut(pane)?.interactive_login()
    }

    pub fn interactive_prompt(&mut self, pane: PaneId, round: u64) -> Option<&mut Prompt> {
        self.interactive_for(pane, round)?.prompt.as_mut()
    }

    pub fn answer_interactive(&mut self, pane: PaneId, round: u64) {
        if let Some(mut prompt) = self
            .interactive_for(pane, round)
            .and_then(|l| l.prompt.take())
        {
            let answers = prompt
                .fields
                .iter_mut()
                .map(|(_, secret)| secret.take())
                .collect();
            self.send(Command::AnswerInteractive {
                pane,
                round,
                answers,
            });
        }
    }

    pub fn cancel_interactive(&mut self, pane: PaneId, round: u64) {
        if self.interactive_for(pane, round).is_some() {
            self.close(pane);
        }
    }
}

#[cfg(test)]
mod tests;
