use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlayState {
    #[default]
    Ready,
    Launching,
    Running,
    Retry(String),
    Untracked(String),
}

#[derive(Default)]
pub(crate) struct PlayStates(BTreeMap<u32, PlayState>);

impl PlayStates {
    pub fn get(&self, appid: u32) -> PlayState {
        self.0.get(&appid).cloned().unwrap_or_default()
    }

    pub fn begin(&mut self, appid: u32) -> bool {
        if matches!(self.get(appid), PlayState::Launching | PlayState::Running) {
            return false;
        }
        self.0.insert(appid, PlayState::Launching);
        true
    }

    pub fn running(&mut self, appid: u32) {
        self.0.insert(appid, PlayState::Running);
    }

    pub fn finish(&mut self, appid: u32, error: Option<&str>) {
        if let Some(reason) = error {
            self.0.insert(appid, PlayState::Retry(reason.to_owned()));
        } else {
            self.0.remove(&appid);
        }
    }

    pub fn untracked(&mut self, appid: u32, reason: &str) {
        self.0
            .insert(appid, PlayState::Untracked(reason.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_duplicate_launches_until_the_game_finishes() {
        let mut states = PlayStates::default();
        assert_eq!(states.get(42), PlayState::Ready);
        assert!(states.begin(42));
        assert_eq!(states.get(42), PlayState::Launching);
        assert!(!states.begin(42));
        states.running(42);
        assert_eq!(states.get(42), PlayState::Running);
        assert!(!states.begin(42));
        states.finish(42, None);
        assert_eq!(states.get(42), PlayState::Ready);
        assert!(states.begin(42));
    }

    #[test]
    fn failure_is_retryable_and_other_games_are_independent() {
        let mut states = PlayStates::default();
        assert!(states.begin(42));
        assert!(states.begin(43));
        states.finish(42, Some("Steam failed"));
        assert_eq!(states.get(42), PlayState::Retry("Steam failed".into()));
        assert_eq!(states.get(43), PlayState::Launching);
        assert!(states.begin(42));
        assert_eq!(states.get(42), PlayState::Launching);
    }

    #[test]
    fn untracked_launch_can_be_retried_without_claiming_it_stopped() {
        let mut states = PlayStates::default();
        assert!(states.begin(42));
        states.untracked(42, "Game status unavailable");
        assert_eq!(
            states.get(42),
            PlayState::Untracked("Game status unavailable".into())
        );
        assert!(states.begin(42));
    }
}
