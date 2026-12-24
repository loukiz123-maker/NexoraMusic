//! Параметры эквалайзера и предусилителя.
//!
//! Модуль не зависит от GStreamer и GTK: здесь только модель настроек,
//! пресеты и расчёты, которые можно покрыть unit-тестами. Применение
//! настроек к реальному аудиодвижку находится в `audio.rs`.

use serde::{Deserialize, Serialize};

pub(crate) const BAND_COUNT: usize = 10;

/// Номинальные центры полос, которые показывает интерфейс.
pub(crate) const BAND_FREQUENCIES_HZ: [f64; BAND_COUNT] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

pub(crate) const MIN_GAIN_DB: f64 = -12.0;
pub(crate) const MAX_GAIN_DB: f64 = 12.0;
pub(crate) const MIN_PREAMP_DB: f64 = -12.0;
pub(crate) const MAX_PREAMP_DB: f64 = 12.0;
pub(crate) const MIN_Q: f64 = 0.3;
pub(crate) const MAX_Q: f64 = 4.0;
pub(crate) const MIN_LIMITER_DB: f64 = -12.0;
pub(crate) const MAX_LIMITER_DB: f64 = 0.0;
pub(crate) const DEFAULT_LIMITER_DB: f64 = -1.5;

/// Коэффициент передачи лимитера выше порога. `audiodynamic` трактует
/// это значение как наклон передаточной характеристики: 1.0 — без
/// обработки, меньшее значение — более сильное ограничение.
pub(crate) const LIMITER_SLOPE: f32 = 0.12;

/// Одна кривая эквалайзера: 10 полос, предусиление, ширина полос и лимитер.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EqCurve {
    pub bands: [f64; BAND_COUNT],
    pub preamp_db: f64,
    pub q: f64,
    pub limiter: bool,
    pub limiter_threshold_db: f64,
}

impl Default for EqCurve {
    fn default() -> Self {
        Self {
            bands: [0.0; BAND_COUNT],
            preamp_db: 0.0,
            q: 1.0,
            limiter: false,
            limiter_threshold_db: DEFAULT_LIMITER_DB,
        }
    }
}

impl EqCurve {
    pub(crate) fn flat() -> Self {
        Self::default()
    }

    /// Приводит значения к безопасному диапазону. Вызывается после загрузки
    /// настроек и после ручного ввода, чтобы битый JSON не сломал движок.
    pub(crate) fn sanitized(mut self) -> Self {
        for gain in &mut self.bands {
            *gain = clamp_finite(*gain, MIN_GAIN_DB, MAX_GAIN_DB);
        }
        self.preamp_db = clamp_finite(self.preamp_db, MIN_PREAMP_DB, MAX_PREAMP_DB);
        self.q = clamp_finite(self.q, MIN_Q, MAX_Q);
        self.limiter_threshold_db =
            clamp_finite(self.limiter_threshold_db, MIN_LIMITER_DB, MAX_LIMITER_DB);
        self
    }

    pub(crate) fn is_flat(&self) -> bool {
        self.bands.iter().all(|gain| gain.abs() < 0.05)
            && self.preamp_db.abs() < 0.05
            && (self.q - 1.0).abs() < 0.05
    }

    pub(crate) fn max_boost_db(&self) -> f64 {
        self.bands
            .iter()
            .fold(0.0_f64, |acc, gain| acc.max(gain.max(0.0)))
    }

    /// Оставшийся запас до 0 dBFS: положительный, пока сумма предусиления
    /// и максимального подъёма полос не выводит сигнал за шкалу.
    pub(crate) fn headroom_db(&self) -> f64 {
        -(self.preamp_db + self.max_boost_db())
    }

    /// Грубая оценка риска перегрузки без учёта лимитера.
    pub(crate) fn clipping_risk(&self) -> bool {
        self.headroom_db() < 0.0
    }

    /// Ширина полосы в герцах для параметрического эквалайзера
    /// (`equalizer-nbands`), рассчитанная из Q-фактора.
    pub(crate) fn bandwidth_hz(&self, frequency: f64) -> f64 {
        bandwidth_hz(frequency, self.q)
    }
}

/// Настройки эквалайзера целиком. По умолчанию эквалайзер выключен:
/// DSP-цепочка не создаётся и не подключается к playbin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EqSettings {
    pub enabled: bool,
    pub active_slot: u8,
    pub slots: [EqCurve; 2],
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            active_slot: 0,
            slots: [EqCurve::default(), EqCurve::default()],
        }
    }
}

impl EqSettings {
    pub(crate) fn curve(&self) -> &EqCurve {
        &self.slots[usize::from(self.active_slot.min(1))]
    }

    pub(crate) fn curve_mut(&mut self) -> &mut EqCurve {
        let slot = usize::from(self.active_slot.min(1));
        &mut self.slots[slot]
    }

    /// Переключение A/B: редактируемая кривая уже сохранена в активном слоте,
    /// поэтому достаточно сменить индекс. Настройки второго слота не теряются.
    pub(crate) fn switch_slot(&mut self) {
        self.active_slot = if self.active_slot == 0 { 1 } else { 0 };
    }

    pub(crate) fn sanitized(mut self) -> Self {
        self.active_slot = self.active_slot.min(1);
        self.slots = [
            self.slots[0].clone().sanitized(),
            self.slots[1].clone().sanitized(),
        ];
        self
    }
}

pub(crate) struct Preset {
    pub(crate) name: &'static str,
    pub(crate) bands: [f64; BAND_COUNT],
    pub(crate) preamp_db: f64,
}

pub(crate) const PRESETS: &[Preset] = &[
    Preset {
        name: "Flat",
        bands: [0.0; BAND_COUNT],
        preamp_db: 0.0,
    },
    Preset {
        name: "Рок",
        bands: [5.0, 4.0, 2.0, 0.0, -2.0, -1.0, 2.0, 4.0, 5.0, 5.0],
        preamp_db: -3.0,
    },
    Preset {
        name: "Поп",
        bands: [-1.0, 2.0, 4.0, 5.0, 4.0, 1.0, -1.0, -1.0, 1.0, 2.0],
        preamp_db: -2.0,
    },
    Preset {
        name: "Джаз",
        bands: [3.0, 2.0, 1.0, 2.0, -1.0, -1.0, 0.0, 1.0, 2.0, 3.0],
        preamp_db: -1.0,
    },
    Preset {
        name: "Классика",
        bands: [4.0, 3.0, 2.0, 1.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0],
        preamp_db: -2.0,
    },
    Preset {
        name: "Электроника",
        bands: [5.0, 4.0, 1.0, 0.0, -2.0, 2.0, 1.0, 1.0, 4.0, 5.0],
        preamp_db: -3.0,
    },
    Preset {
        name: "Вокал",
        bands: [-2.0, -1.0, 0.0, 2.0, 5.0, 5.0, 4.0, 2.0, 0.0, -1.0],
        preamp_db: -3.0,
    },
    Preset {
        name: "Бас-буст",
        bands: [8.0, 7.0, 5.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        preamp_db: -5.0,
    },
    Preset {
        name: "Высокие",
        bands: [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 3.0, 5.0, 6.0, 7.0],
        preamp_db: -4.0,
    },
    Preset {
        name: "Громкость (V)",
        bands: [6.0, 5.0, 3.0, 0.0, -3.0, -1.0, 2.0, 4.0, 5.0, 6.0],
        preamp_db: -4.0,
    },
];

pub(crate) fn preset_names() -> Vec<&'static str> {
    PRESETS.iter().map(|preset| preset.name).collect()
}

pub(crate) fn preset_by_name(name: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|preset| preset.name == name)
}

/// Пресеты меняют форму кривой и предусиление, но не трогают ширину полос,
/// Q и настройки лимитера: их пользователь задаёт отдельно.
pub(crate) fn apply_preset(curve: &mut EqCurve, preset: &Preset) {
    curve.bands = preset.bands;
    curve.preamp_db = preset.preamp_db;
}

pub(crate) fn db_to_amplitude(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

pub(crate) fn bandwidth_hz(frequency: f64, q: f64) -> f64 {
    let q = clamp_finite(q, MIN_Q, MAX_Q);
    clamp_finite(frequency / q, 8.0, 20_000.0)
}

pub(crate) fn band_label(frequency: f64) -> String {
    if frequency >= 1000.0 {
        let khz = frequency / 1000.0;
        if (khz - khz.round()).abs() < f64::EPSILON {
            format!("{:.0}k", khz)
        } else {
            format!("{khz:.1}k")
        }
    } else {
        format!("{frequency:.0}")
    }
}

pub(crate) fn format_db(value: f64) -> String {
    if value.abs() < 0.05 {
        "0.0".to_owned()
    } else {
        format!("{value:+.1}")
    }
}

fn clamp_finite(value: f64, min: f64, max: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        0.0_f64.clamp(min, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equalizer_is_disabled_and_flat_by_default() {
        let settings = EqSettings::default();
        assert!(!settings.enabled);
        assert!(settings.curve().is_flat());
        assert_eq!(settings.curve().preamp_db, 0.0);
        assert!(!settings.curve().limiter);
        assert_eq!(settings.active_slot, 0);
    }

    #[test]
    fn every_preset_stays_inside_engine_limits() {
        for preset in PRESETS {
            for (index, gain) in preset.bands.iter().enumerate() {
                assert!(
                    (MIN_GAIN_DB..=MAX_GAIN_DB).contains(gain),
                    "пресет «{}», полоса {index}: {gain} dB вне диапазона",
                    preset.name
                );
            }
            assert!((MIN_PREAMP_DB..=MAX_PREAMP_DB).contains(&preset.preamp_db));
        }
    }

    #[test]
    fn preset_lookup_and_apply_keep_q_and_limiter() {
        let mut curve = EqCurve {
            q: 2.0,
            limiter: true,
            limiter_threshold_db: -3.0,
            ..EqCurve::default()
        };
        let rock = preset_by_name("Рок").expect("пресет «Рок» должен существовать");
        apply_preset(&mut curve, rock);
        assert_eq!(curve.bands, rock.bands);
        assert_eq!(curve.preamp_db, rock.preamp_db);
        assert_eq!(curve.q, 2.0);
        assert!(curve.limiter);
        assert!(preset_by_name("Нет такого").is_none());
        assert_eq!(preset_names()[0], "Flat");
    }

    #[test]
    fn sanitizing_clamps_broken_values_instead_of_panicking() {
        let broken = EqCurve {
            bands: [
                f64::NAN,
                40.0,
                -40.0,
                f64::INFINITY,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
            preamp_db: 100.0,
            q: 0.0,
            limiter: true,
            limiter_threshold_db: -100.0,
        }
        .sanitized();
        assert_eq!(broken.bands[0], 0.0);
        assert_eq!(broken.bands[1], MAX_GAIN_DB);
        assert_eq!(broken.bands[2], MIN_GAIN_DB);
        assert_eq!(broken.bands[3], 0.0);
        assert_eq!(broken.preamp_db, MAX_PREAMP_DB);
        assert_eq!(broken.q, MIN_Q);
        assert_eq!(broken.limiter_threshold_db, MIN_LIMITER_DB);

        let settings = EqSettings {
            enabled: true,
            active_slot: 9,
            slots: [EqCurve::default(), EqCurve::default()],
        }
        .sanitized();
        assert_eq!(settings.active_slot, 1);
    }

    #[test]
    fn headroom_detects_boosting_without_cuts() {
        let flat = EqCurve::default();
        assert_eq!(flat.headroom_db(), 0.0);
        assert!(!flat.clipping_risk());

        let boosted = EqCurve {
            bands: [6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            preamp_db: 0.0,
            ..EqCurve::default()
        };
        assert_eq!(boosted.headroom_db(), -6.0);
        assert!(boosted.clipping_risk());

        let compensated = EqCurve {
            preamp_db: -6.0,
            ..boosted
        };
        assert_eq!(compensated.headroom_db(), 0.0);
        assert!(!compensated.clipping_risk());
    }

    #[test]
    fn q_factor_maps_to_engine_bandwidth() {
        // Ширина = центр / Q, ограниченная разумными пределами.
        assert_eq!(bandwidth_hz(1000.0, 1.0), 1000.0);
        assert_eq!(bandwidth_hz(1000.0, 2.0), 500.0);
        assert_eq!(bandwidth_hz(31.0, MAX_Q), 8.0);
        assert_eq!(bandwidth_hz(16000.0, MIN_Q), 20_000.0);
        let curve = EqCurve {
            q: 0.5,
            ..EqCurve::default()
        };
        assert_eq!(curve.bandwidth_hz(2000.0), 4000.0);
    }

    #[test]
    fn band_labels_and_db_formatting_are_compact() {
        assert_eq!(band_label(31.0), "31");
        assert_eq!(band_label(1000.0), "1k");
        assert_eq!(band_label(16000.0), "16k");
        assert_eq!(format_db(0.0), "0.0");
        assert_eq!(format_db(3.0), "+3.0");
        assert_eq!(format_db(-1.5), "-1.5");
        assert!((db_to_amplitude(0.0) - 1.0).abs() < 1e-9);
        assert!((db_to_amplitude(6.0206) - 2.0).abs() < 1e-3);
    }

    #[test]
    fn ab_slots_round_trip_through_json_and_survive_switch() {
        let mut settings = EqSettings::default();
        settings.enabled = true;
        settings.curve_mut().bands[3] = 5.5;
        settings.curve_mut().limiter = true;
        settings.switch_slot();
        settings.curve_mut().bands[3] = -4.0;
        assert_eq!(settings.curve().bands[3], -4.0);
        settings.switch_slot();
        assert_eq!(settings.curve().bands[3], 5.5);

        let json = serde_json::to_string(&settings).unwrap();
        let loaded: EqSettings = serde_json::from_str(&json).unwrap();
        assert!(loaded.enabled);
        assert_eq!(loaded.slots[0].bands[3], 5.5);
        assert_eq!(loaded.slots[1].bands[3], -4.0);
        assert!(loaded.slots[0].limiter);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults_for_older_settings_files() {
        let loaded: EqSettings = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert!(loaded.enabled);
        assert_eq!(loaded.active_slot, 0);
        assert!(loaded.curve().is_flat());
        assert_eq!(loaded.curve().limiter_threshold_db, DEFAULT_LIMITER_DB);
    }
}
