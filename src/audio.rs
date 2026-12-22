use gst::prelude::*;

pub(crate) fn playback_error_message(source: &str, error: &str, debug: Option<&str>) -> String {
    let debug = debug
        .filter(|details| !details.trim().is_empty())
        .map(|details| format!(" Технические детали: {details}"))
        .unwrap_or_default();
    format!(
        "Ошибка GStreamer в компоненте «{source}»: {error}.{debug} Проверьте доступность кодека и GStreamer plugins, аудиовыход PipeWire/PulseAudio и системную громкость."
    )
}

/// Локальная абстракция над одним синхронизированным GStreamer playbin.
pub(crate) struct AudioEngine {
    pipeline: gst::Element,
    bus: gst::Bus,
}

impl AudioEngine {
    pub(crate) fn new(initial_volume: f64) -> Result<Self, String> {
        let pipeline = gst::ElementFactory::make("playbin")
            .build()
            .map_err(|error| format!("Не удалось создать GStreamer playbin: {error}"))?;
        let bus = pipeline
            .bus()
            .ok_or_else(|| "У аудиодвижка отсутствует системная шина сообщений".to_owned())?;
        pipeline.set_property("volume", initial_volume.clamp(0.0, 1.0));
        Ok(Self { pipeline, bus })
    }

    pub(crate) fn set_state(
        &self,
        state: gst::State,
    ) -> Result<gst::StateChangeSuccess, gst::StateChangeError> {
        self.pipeline.set_state(state)
    }

    pub(crate) fn set_uri(&self, uri: &str) {
        self.pipeline.set_property("uri", uri);
    }

    pub(crate) fn set_volume(&self, volume: f64) {
        self.pipeline.set_property("volume", volume.clamp(0.0, 1.0));
    }

    pub(crate) fn seek_seconds(&self, seconds: u64) -> bool {
        let duration = self.duration_seconds();
        let bounded = crate::domain::bounded_seek_seconds(seconds, duration);
        self.pipeline
            .seek_simple(
                gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
                gst::ClockTime::from_seconds(bounded),
            )
            .is_ok()
    }

    pub(crate) fn position_seconds(&self) -> u64 {
        self.pipeline
            .query_position::<gst::ClockTime>()
            .map(|v| v.seconds())
            .unwrap_or(0)
    }

    pub(crate) fn duration_seconds(&self) -> u64 {
        self.pipeline
            .query_duration::<gst::ClockTime>()
            .map(|v| v.seconds())
            .unwrap_or(0)
    }

    pub(crate) fn pop_playback_message(&self) -> Option<gst::Message> {
        self.bus.timed_pop_filtered(
            gst::ClockTime::ZERO,
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::playback_error_message;

    #[test]
    fn backend_error_diagnostic_identifies_component_and_recovery_checks() {
        let message = playback_error_message(
            "playbin0",
            "No decoder available",
            Some("missing decoder plugin"),
        );
        assert!(message.contains("playbin0"));
        assert!(message.contains("No decoder available"));
        assert!(message.contains("missing decoder plugin"));
        assert!(message.contains("PipeWire/PulseAudio"));
    }

    #[test]
    fn backend_error_diagnostic_omits_empty_technical_details() {
        let message = playback_error_message("autoaudiosink0", "Device unavailable", Some(" "));
        assert!(message.contains("autoaudiosink0"));
        assert!(message.contains("Device unavailable"));
        assert!(!message.contains("Технические детали:"));
    }
}
