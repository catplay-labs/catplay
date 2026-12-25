use super::*;

#[derive(Default)]
pub(super) struct Media {
    pub(super) phone: Option<u64>,
    pub(super) music: Option<u64>,
    pub(super) paused: bool,
    pub(super) blocked: bool,
    pub(super) playing: Option<(u64, PcmWriter)>,
    pub(super) generation: u64,
}

impl Media {
    pub(super) fn discard(&mut self, link: &CarManager) {
        if let Some((_, writer)) = self.playing.take() {
            link.audio(Role::Media)
                .dropped
                .fetch_add(writer.stats().buffered_samples as u64, Ordering::Relaxed);
        }
        self.generation += 1;
    }

    pub(super) fn retire(&mut self, link: &CarManager) {
        if self.playing.is_some() {
            link.sink().media(Music::Ended);
        }
        self.discard(link);
    }

    pub(super) fn play(&mut self, link: &CarManager, stream: Playback, player: &mut Player) -> AppResult<()> {
        player.discard_old_prefix(self.generation);
        if self.blocked || self.phone != Some(stream.phone) || self.music.is_some_and(|id| id > stream.id) || !link.ready() {
            player.discard();
            return Ok(());
        }
        self.paused = false;
        if let Some((id, writer)) = &mut self.playing
            && *id == stream.id
        {
            player.play(writer);
            return Ok(());
        }
        if player.readable() == 0 {
            return Ok(());
        }
        self.music = Some(stream.id);
        if self.playing.is_some() {
            self.retire(link);
        }
        let mut writer = link.pcm_writer(PcmRole::Media, stream.format)?;
        player.play(&mut writer);
        self.playing = Some((stream.id, writer));
        Ok(())
    }
}

impl AudioArbiter {
    // Pause retains the PCM writer. Only manual diagnostics need to distinguish
    // it from an actively playing stream.
    pub(in crate::audio) fn note_media_pause(&self, stream: Playback) {
        let mut media = self.media();
        if media.phone == Some(stream.phone) && media.music == Some(stream.id) {
            media.paused = true;
        }
    }
}
