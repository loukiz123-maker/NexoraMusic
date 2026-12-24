use crate::eq::{self, EqCurve, BAND_COUNT, BAND_FREQUENCIES_HZ};
use gst::prelude::*;
use std::cell::RefCell;

pub(crate) fn playback_error_message(source: &str, error: &str, debug: Option<&str>) -> String {
    let debug = debug
        .filter(|details| !details.trim().is_empty())
        .map(|details| format!(" Технические детали: {details}"))
        .unwrap_or_default();
    format!(
        "Ошибка GStreamer в компоненте «{source}»: {error}.{debug} Проверьте доступность кодека и GStreamer plugins, аудиовыход PipeWire/PulseAudio и системную громкость."
    )
}

/// Что из DSP-элементов реально установлено в системе.
/// Проверяется один раз при старте через `gst::ElementFactory::find`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EqSupport {
    /// `equalizer-10bands`: 10 полос с фиксированной шириной.
    pub(crate) graphic: bool,
    /// `equalizer-nbands`: параметрический эквалайзер с шириной полос (Q).
    pub(crate) parametric: bool,
    /// `volume`: предусиление.
    pub(crate) preamp: bool,
    /// `audiodynamic`: мягкий лимитер.
    pub(crate) limiter: bool,
    /// `level`: индикатор пикового уровня.
    pub(crate) meter: bool,
}

impl EqSupport {
    pub(crate) fn detect() -> Self {
        Self {
            graphic: gst::ElementFactory::find("equalizer-10bands").is_some(),
            parametric: gst::ElementFactory::find("equalizer-nbands").is_some(),
            preamp: gst::ElementFactory::find("volume").is_some(),
            limiter: gst::ElementFactory::find("audiodynamic").is_some(),
            meter: gst::ElementFactory::find("level").is_some(),
        }
    }

    /// Без предусилителя и без одного из эквалайзеров DSP собрать нельзя.
    /// В этом случае эквалайзер остаётся выключенным, а интерфейс объясняет причину.
    pub(crate) fn engine_available(&self) -> bool {
        self.preamp && (self.parametric || self.graphic)
    }

    /// Ширина полос управляется только `equalizer-nbands`.
    pub(crate) fn q_supported(&self) -> bool {
        self.parametric
    }

    pub(crate) fn describe(&self) -> String {
        if !self.engine_available() {
            return "DSP-эквалайзер недоступен: в системе нет элементов GStreamer equalizer-nbands/equalizer-10bands или volume. Установите пакет gst-plugins-good (плагин audiofx).".to_owned();
        }
        let engine = if self.parametric {
            "параметрический equalizer-nbands, 10 полос"
        } else {
            "equalizer-10bands, фиксированная ширина полос"
        };
        let limiter = if self.limiter {
            "мягкий лимитер audiodynamic"
        } else {
            "лимитер недоступен (gst-plugins-good)"
        };
        let meter = if self.meter {
            "измеритель пиков level"
        } else {
            "измеритель пиков недоступен, показан расчётный запас"
        };
        format!("Движок: {engine}; {limiter}; {meter}")
    }
}

fn make_element(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(name).build().map_err(|error| {
        format!("GStreamer не смог создать элемент «{name}»: {error}. Проверьте пакет gst-plugins-good.")
    })
}

fn set_enum_nick(object: &impl IsA<glib::Object>, property: &str, nick: &str) -> bool {
    let Some(pspec) = object.find_property(property) else {
        return false;
    };
    let Some(enum_class) = glib::EnumClass::with_type(pspec.value_type()) else {
        return false;
    };
    let Some(value) = enum_class.value_by_name(nick) else {
        return false;
    };
    object.set_property_from_value(property, &value.to_value(&enum_class));
    true
}

struct EqChain {
    bin: gst::Element,
    equalizer: gst::Element,
    preamp: gst::Element,
    limiter: Option<gst::Element>,
    parametric: bool,
}

impl EqChain {
    /// Собирает разрывную цепочку `audioconvert → preamp → equalizer →
    /// [лимитер] → [level] → audioconvert` внутри bin с ghost-падами.
    fn build(support: EqSupport) -> Result<Self, String> {
        let bin = gst::Bin::new();
        // Имя нужно только для диагностики в сообщениях GStreamer.
        bin.set_property("name", "nexora-eq");
        let convert_in = make_element("audioconvert")?;
        let preamp = make_element("volume")?;
        let convert_out = make_element("audioconvert")?;

        let (equalizer, parametric) = if support.parametric {
            let element = gst::ElementFactory::make("equalizer-nbands")
                .property("num-bands", BAND_COUNT as u32)
                .build()
                .map_err(|error| {
                    format!("Не удалось создать параметрический эквалайзер: {error}")
                })?;
            (element, true)
        } else {
            (make_element("equalizer-10bands")?, false)
        };

        let limiter = if support.limiter {
            Some(make_element("audiodynamic")?)
        } else {
            None
        };
        let meter = if support.meter {
            Some(
                gst::ElementFactory::make("level")
                    .property("post-messages", true)
                    .build()
                    .map_err(|error| format!("Не удалось создать измеритель уровня: {error}"))?,
            )
        } else {
            None
        };

        for element in [&convert_in, &preamp, &equalizer, &convert_out] {
            bin.add(element)
                .map_err(|error| format!("Не удалось собрать DSP-цепочку: {error}"))?;
        }
        for element in limiter.iter().chain(meter.iter()) {
            bin.add(element)
                .map_err(|error| format!("Не удалось собрать DSP-цепочку: {error}"))?;
        }

        let mut chain: Vec<&gst::Element> = vec![&convert_in, &preamp, &equalizer];
        chain.extend(limiter.iter());
        chain.extend(meter.iter());
        chain.push(&convert_out);
        gst::Element::link_many(chain)
            .map_err(|error| format!("Не удалось соединить элементы DSP-цепочки: {error}"))?;

        let sink_pad = convert_in
            .static_pad("sink")
            .ok_or_else(|| "У DSP-цепочки нет входного пада".to_owned())?;
        let source_pad = convert_out
            .static_pad("src")
            .ok_or_else(|| "У DSP-цепочки нет выходного пада".to_owned())?;
        let ghost_sink = gst::GhostPad::with_target(&sink_pad)
            .map_err(|error| format!("Не удалось создать вход DSP: {error}"))?;
        let ghost_source = gst::GhostPad::with_target(&source_pad)
            .map_err(|error| format!("Не удалось создать выход DSP: {error}"))?;
        bin.add_pad(&ghost_sink)
            .map_err(|error| format!("Не удалось подключить вход DSP: {error}"))?;
        bin.add_pad(&ghost_source)
            .map_err(|error| format!("Не удалось подключить выход DSP: {error}"))?;

        Ok(Self {
            bin: bin.upcast::<gst::Element>(),
            equalizer,
            preamp,
            limiter,
            parametric,
        })
    }

    /// Переносит текущую кривую в живой движок. Вызывается на каждое
    /// движение ползунка, поэтому использует только дешёвые `set_property`.
    fn apply(&self, curve: &EqCurve) -> Result<(), String> {
        self.preamp
            .set_property("volume", eq::db_to_amplitude(curve.preamp_db));

        if self.parametric {
            let proxy = self
                .equalizer
                .dynamic_cast_ref::<gst::ChildProxy>()
                .ok_or_else(|| "equalizer-nbands не предоставляет доступ к полосам".to_owned())?;
            for (index, frequency) in BAND_FREQUENCIES_HZ.iter().enumerate() {
                let band = proxy
                    .child_by_index(index as u32)
                    .ok_or_else(|| format!("Полоса {} недоступна в equalizer-nbands", index + 1))?;
                band.set_property("gain", curve.bands[index]);
                band.set_property("freq", *frequency);
                band.set_property("bandwidth", curve.bandwidth_hz(*frequency));
            }
        } else {
            for (index, gain) in curve.bands.iter().enumerate() {
                self.equalizer
                    .set_property(format!("band{index}").as_str(), *gain);
            }
        }

        if let Some(limiter) = &self.limiter {
            // `mode`/`characteristics` — перечисления; если их не удалось
            // выставить, лимитер продолжит работать в режиме hard-knee.
            set_enum_nick(limiter, "mode", "compressor");
            set_enum_nick(
                limiter,
                "characteristics",
                if curve.limiter {
                    "soft-knee"
                } else {
                    "hard-knee"
                },
            );
            let threshold = eq::db_to_amplitude(curve.limiter_threshold_db) as f32;
            limiter.set_property("threshold", threshold.clamp(0.0, 1.0));
            limiter.set_property(
                "ratio",
                if curve.limiter {
                    eq::LIMITER_SLOPE
                } else {
                    1.0_f32
                },
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PlaybackFailure {
    pub(crate) source: String,
    pub(crate) message: String,
    pub(crate) debug: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct BusEvents {
    pub(crate) eos: bool,
    pub(crate) failure: Option<PlaybackFailure>,
    pub(crate) peak_db: Option<f64>,
}

/// Локальная абстракция над одним синхронизированным GStreamer playbin.
/// Эквалайзер подключается как `audio-filter` только когда он включён:
/// по умолчанию pipeline остаётся ровно тем же, что и раньше.
pub(crate) struct AudioEngine {
    pipeline: gst::Element,
    bus: gst::Bus,
    eq_chain: RefCell<Option<EqChain>>,
    support: EqSupport,
}

impl AudioEngine {
    pub(crate) fn new(initial_volume: f64) -> Result<Self, String> {
        let pipeline = gst::ElementFactory::make("playbin")
            .name("nexora-playbin")
            .build()
            .map_err(|error| format!("Не удалось создать GStreamer playbin: {error}"))?;
        let bus = pipeline
            .bus()
            .ok_or_else(|| "У аудиодвижка отсутствует системная шина сообщений".to_owned())?;
        pipeline.set_property("volume", initial_volume.clamp(0.0, 1.0));
        Ok(Self {
            pipeline,
            bus,
            eq_chain: RefCell::new(None),
            support: EqSupport::detect(),
        })
    }

    pub(crate) fn eq_support(&self) -> EqSupport {
        self.support
    }

    pub(crate) fn eq_active(&self) -> bool {
        self.eq_chain.borrow().is_some()
    }

    /// Включает эквалайзер (создаёт DSP-цепочку при первом вызове) и
    /// применяет кривую. Возвращает ошибку, если DSP недоступен.
    pub(crate) fn set_eq(&self, curve: &EqCurve) -> Result<(), String> {
        if !self.support.engine_available() {
            return Err(self.support.describe());
        }
        let mut guard = self.eq_chain.borrow_mut();
        if let Some(chain) = guard.as_ref() {
            return chain.apply(curve);
        }
        let chain = EqChain::build(self.support)?;
        chain.apply(curve)?;
        self.pipeline
            .set_property_from_value("audio-filter", &chain.bin.to_value());
        *guard = Some(chain);
        Ok(())
    }

    /// Полный bypass: DSP отсоединяется от playbin и освобождается,
    /// поэтому выключенный эквалайзер не тратит CPU на обработку.
    pub(crate) fn clear_eq(&self) {
        if self.eq_chain.borrow().is_none() {
            return;
        }
        // Сначала отвязываем bin от playbin, иначе играющий поток продолжает
        // проходить через эквалайзер, пока он ещё подключён.
        self.pipeline
            .set_property_from_value("audio-filter", &None::<&gst::Element>.to_value());
        *self.eq_chain.borrow_mut() = None;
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

    /// Забирает все накопившиеся сообщения playbin: конец трека, ошибку
    /// и показания измерителя уровня из DSP-цепочки.
    pub(crate) fn poll_events(&self) -> BusEvents {
        let mut events = BusEvents::default();
        while let Some(message) = self.bus.timed_pop_filtered(
            gst::ClockTime::ZERO,
            &[
                gst::MessageType::Eos,
                gst::MessageType::Error,
                gst::MessageType::Element,
            ],
        ) {
            match message.view() {
                gst::MessageView::Eos(..) => events.eos = true,
                gst::MessageView::Error(err) => {
                    events.failure = Some(PlaybackFailure {
                        source: message
                            .src()
                            .map(|source| source.name().to_string())
                            .unwrap_or_else(|| "неизвестный компонент".to_owned()),
                        message: err.error().to_string(),
                        debug: err.debug().map(|details| details.to_string()),
                    });
                }
                gst::MessageView::Element(_) => {
                    // `level` публикует показания как структуру element-сообщения.
                    if let Some(structure) = message.structure() {
                        if structure.name() == "level" {
                            if let Some(peak) = peak_from_level(structure) {
                                events.peak_db = Some(peak);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        events
    }
}

fn peak_from_level(structure: &gst::StructureRef) -> Option<f64> {
    let peaks = structure.get::<glib::ValueArray>("peak").ok()?;
    let values: Vec<f64> = peaks
        .as_slice()
        .iter()
        .filter_map(|value| value.get::<f64>().ok())
        .collect();
    peak_from_values(&values)
}

/// Наибольший пик по каналам в дБ, ограниченный разумными пределами.
fn peak_from_values(values: &[f64]) -> Option<f64> {
    let peak = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    peak.is_finite().then_some(peak.clamp(-120.0, 24.0))
}

#[cfg(test)]
mod tests {
    use super::{peak_from_values, playback_error_message, AudioEngine, EqChain, EqSupport};
    use crate::eq::{self, EqCurve, EqSettings};
    use glib::prelude::*;
    use gst::prelude::*;

    /// `gst::init` не безопасен при одновременном вызове из нескольких
    /// тестовых потоков, поэтому инициализация выполняется ровно один раз,
    /// а тесты движка выполняются по очереди.
    fn gst_lock() -> Option<std::sync::MutexGuard<'static, ()>> {
        use std::sync::{Mutex, Once};
        static INIT: Once = Once::new();
        static LOCK: Mutex<()> = Mutex::new(());
        static READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        INIT.call_once(|| {
            READY.store(gst::init().is_ok(), std::sync::atomic::Ordering::Relaxed);
        });
        if !READY.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        Some(LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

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

    /// Значения, которые уходят в GStreamer, должны всегда попадать в
    /// допустимые диапазоны свойств `volume`, `equalizer-*` и `audiodynamic`.
    #[test]
    fn engine_parameters_stay_inside_gstreamer_property_ranges() {
        let curve = EqCurve {
            bands: [42.0, -42.0, f64::NAN, 0.0, 3.0, 0.0, 0.0, 0.0, 0.0, 100.0],
            preamp_db: 99.0,
            q: 0.0,
            limiter: true,
            limiter_threshold_db: 3.0,
        }
        .sanitized();
        for (index, gain) in curve.bands.iter().enumerate() {
            assert!(
                (-24.0..=12.0).contains(gain),
                "полоса {index}: {gain} dB не входит в диапазон equalizer-*"
            );
        }
        let preamp = crate::eq::db_to_amplitude(curve.preamp_db);
        assert!((0.0..=10.0).contains(&preamp), "volume вне диапазона 0..10");
        let threshold = crate::eq::db_to_amplitude(curve.limiter_threshold_db) as f32;
        assert!((0.0..=1.0).contains(&threshold));
        assert!((0.0..=1.0).contains(&crate::eq::LIMITER_SLOPE));
    }

    #[test]
    fn default_settings_request_no_dsp_at_all() {
        let settings = EqSettings::default();
        // Bypass по умолчанию: enabled=false означает, что audio-filter не
        // выставляется и граф остаётся ровно тем же, что и без эквалайзера.
        assert!(!settings.enabled);
    }

    /// Пики приходят по каналам: берётся худший и ограничивается пределами.
    #[test]
    fn level_peak_uses_loudest_channel_and_ignores_empty_meter() {
        let peak = peak_from_values(&[-24.0, -6.5, -40.0]).expect("пик должен читаться");
        assert!((peak + 6.5).abs() < 1e-9, "неожиданный пик: {peak}");
        assert_eq!(peak_from_values(&[]), None);
        assert_eq!(peak_from_values(&[f64::NAN]), None);
        assert_eq!(peak_from_values(&[200.0]), Some(24.0));
    }

    /// Проверяет на настоящих элементах GStreamer, что значения ползунков
    /// действительно доходят до свойств движка, а не только до интерфейса.
    #[test]
    fn eq_chain_writes_curve_into_real_gstreamer_elements() {
        let Some(_guard) = gst_lock() else {
            return;
        };
        let support = EqSupport::detect();
        if !support.engine_available() {
            eprintln!("DSP-элементы не установлены: тест движка пропущен");
            return;
        }
        let chain = EqChain::build(support).expect("DSP-цепочка должна собираться");
        let mut curve = EqCurve::default();
        curve.bands[5] = 6.0;
        curve.preamp_db = -3.0;
        curve.q = 2.0;
        chain.apply(&curve).expect("кривая должна примениться");

        let preamp = chain.preamp.property::<f64>("volume");
        assert!(
            (preamp - eq::db_to_amplitude(-3.0)).abs() < 1e-6,
            "preamp не дошёл до volume: {preamp}"
        );
        if chain.parametric {
            let proxy = chain
                .equalizer
                .dynamic_cast_ref::<gst::ChildProxy>()
                .expect("equalizer-nbands должен быть ChildProxy");
            let band = proxy.child_by_index(5).expect("полоса 1 кГц должна быть");
            let gain = band.property::<f64>("gain");
            let frequency = band.property::<f64>("freq");
            let bandwidth = band.property::<f64>("bandwidth");
            assert!((gain - 6.0).abs() < 1e-6, "gain не применился: {gain}");
            assert!(
                (frequency - 1000.0).abs() < 1e-6,
                "частота полосы не 1 кГц: {frequency}"
            );
            assert!(
                (bandwidth - 500.0).abs() < 1e-6,
                "ширина полосы для Q=2 должна быть 500 Гц: {bandwidth}"
            );
        } else {
            let gain = chain.equalizer.property::<f64>("band5");
            assert!((gain - 6.0).abs() < 1e-6, "gain не применился: {gain}");
        }
        if let Some(limiter) = &chain.limiter {
            let threshold = limiter.property::<f32>("threshold");
            assert!(
                (0.0..=1.0).contains(&threshold),
                "порог лимитера вне диапазона: {threshold}"
            );
        }
    }

    /// Bypass должен быть реальным: свойство `audio-filter` у playbin либо
    /// пустое, либо содержит собранный DSP-бин.
    #[test]
    fn playbin_filter_is_empty_by_default_and_cleared_again() {
        let Some(_guard) = gst_lock() else {
            return;
        };
        let Ok(engine) = AudioEngine::new(0.5) else {
            eprintln!("playbin недоступен: тест bypass пропущен");
            return;
        };
        let filter: Option<gst::Element> = engine.pipeline.property("audio-filter");
        assert!(
            filter.is_none(),
            "по умолчанию audio-filter не выставляется"
        );
        assert!(!engine.eq_active());
        if !engine.eq_support().engine_available() {
            return;
        }
        engine
            .set_eq(&EqCurve::default())
            .expect("DSP должен включаться при доступных элементах");
        assert!(engine.eq_active());
        let filter: Option<gst::Element> = engine.pipeline.property("audio-filter");
        assert!(filter.is_some(), "audio-filter должен быть выставлен");
        engine.clear_eq();
        assert!(!engine.eq_active());
        let filter: Option<gst::Element> = engine.pipeline.property("audio-filter");
        assert!(filter.is_none(), "bypass должен снимать audio-filter");
    }
}
