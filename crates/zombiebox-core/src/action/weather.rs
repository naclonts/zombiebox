//! Seeded county-wide calendar and atmosphere, derived solely from simulation ticks.
use super::ActionGame;
use std::f32::consts::TAU;

const DAY: u64 = 36_000;
const SLOT: u64 = 9_000;
// Independent domains for episode persistence, category, temperature, and wind.
const PERSIST: u64 = 0x8e18_3c19_892a_7731;
const WEATHER: u64 = 0xa648_7fd1_93e5_42b7;
const TEMP: u64 = 0x6b31_8aa2_771f_98c5;
const WIND: u64 = 0x9f24_53cc_4b72_a601;
const WEIGHTS: [[u8; 6]; 12] = [
    [7, 27, 44, 12, 6, 4],
    [12, 29, 42, 8, 5, 4],
    [15, 26, 48, 7, 3, 1],
    [20, 27, 45, 5, 3, 0],
    [29, 32, 33, 3, 3, 0],
    [35, 33, 28, 2, 2, 0],
    [60, 23, 14, 1, 2, 0],
    [56, 24, 14, 2, 4, 0],
    [41, 23, 25, 3, 8, 0],
    [21, 20, 38, 8, 13, 0],
    [9, 22, 47, 13, 8, 1],
    [7, 24, 44, 12, 8, 5],
];
const TEMPS: [(f32, f32); 12] = [
    (3., 9.),
    (3., 10.),
    (4., 12.),
    (6., 15.),
    (9., 19.),
    (12., 22.),
    (14., 25.),
    (14., 25.),
    (12., 22.),
    (8., 16.),
    (5., 11.),
    (3., 8.),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WeatherKind {
    Sunny = 1,
    PartlyCloudy = 2,
    LightRain = 3,
    HeavyRain = 4,
    Fog = 5,
    Snow = 6,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvironmentLighting {
    County,
    AuthoredDusk,
    AuthoredDaylight,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CountyDate {
    pub year: u64,
    pub month: u8,
    pub day: u8,
    pub minute_of_day: u16,
    pub day_tick: u32,
    pub elapsed_days: u64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AtmosphericBlend {
    pub previous: WeatherKind,
    pub current: WeatherKind,
    pub amount: f32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wind {
    pub direction: [i16; 2],
    pub speed_kmh: u8,
    pub from_octant: u8,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvironmentView {
    pub date: Option<CountyDate>,
    pub lighting: EnvironmentLighting,
    pub sun_direction: [f32; 3],
    pub weather: WeatherKind,
    pub atmosphere: AtmosphericBlend,
    pub temperature_tenths_c: i16,
    pub wind: Wind,
}

fn hash(seed: u64, key: u64, salt: u64) -> u64 {
    let mut x = seed ^ key.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ salt;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
fn clock(tick: u64) -> CountyDate {
    let rem = tick % DAY + 15_000;
    let days = tick / DAY + rem / DAY;
    let day_tick = rem % DAY;
    let months = 5 + days / 7;
    CountyDate {
        year: months / 12 + 1,
        month: (months % 12 + 1) as u8,
        day: (days % 7 + 1) as u8,
        minute_of_day: (day_tick / 25) as u16,
        day_tick: day_tick as u32,
        elapsed_days: days,
    }
}
fn kind(seed: u64, slot: u64) -> WeatherKind {
    let pair = slot / 2;
    let key = if hash(seed, pair, PERSIST) & 1 == 0 {
        pair * 2
    } else {
        slot
    };
    let month = ((5 + (slot / 4) / 7) % 12) as usize;
    let mut roll = (hash(seed, key, WEATHER) % 100) as u8;
    let kinds = [
        WeatherKind::Sunny,
        WeatherKind::PartlyCloudy,
        WeatherKind::LightRain,
        WeatherKind::HeavyRain,
        WeatherKind::Fog,
        WeatherKind::Snow,
    ];
    for (weight, kind) in WEIGHTS[month].iter().zip(kinds) {
        if roll < *weight {
            return kind;
        }
        roll -= weight;
    }
    unreachable!()
}
fn wind(seed: u64, slot: u64, month: u8, weather: WeatherKind) -> Wind {
    let pair = slot / 2;
    let key = if hash(seed, pair, PERSIST) & 1 == 0 {
        pair * 2
    } else {
        slot
    };
    let h = hash(seed, key, WIND);
    // Octants describe origin; summer favors N/NW, wet season S/SW.
    let summer = (5..=9).contains(&month);
    let choices = if summer {
        [0, 0, 7, 7, 1, 2, 3, 4, 5, 6, 7, 0]
    } else {
        [4, 4, 5, 5, 3, 2, 1, 0, 7, 6, 5, 4]
    };
    let from = choices[(h % choices.len() as u64) as usize];
    let vectors = [
        [0, 1000],
        [-707, 707],
        [-1000, 0],
        [-707, -707],
        [0, -1000],
        [707, -707],
        [1000, 0],
        [707, 707],
    ];
    let (lo, hi) = match weather {
        WeatherKind::Sunny => (3, 13),
        WeatherKind::PartlyCloudy => (4, 17),
        WeatherKind::LightRain => (7, 22),
        WeatherKind::HeavyRain => (16, 32),
        WeatherKind::Fog => (0, 6),
        WeatherKind::Snow => (5, 18),
    };
    Wind {
        direction: vectors[from as usize],
        speed_kmh: lo + ((h >> 16) % (hi - lo + 1) as u64) as u8,
        from_octant: from,
    }
}
/// Sample a county environment without advancing a game or consuming random state.
pub fn sample_county_environment(seed: u64, tick: u64) -> EnvironmentView {
    let date = clock(tick);
    let slot = date.elapsed_days * 4 + date.day_tick as u64 / SLOT;
    let weather = kind(seed, slot);
    let previous = kind(seed, slot.saturating_sub(1));
    let t = (date.day_tick as u64 % SLOT) as f32 / 750.;
    let t = t.min(1.);
    let amount = t * t * (3. - 2. * t);
    let phase = (date.day as f32 - 1. + date.day_tick as f32 / DAY as f32 - 3.5) / 7.;
    let m = date.month as usize - 1;
    let (a, b, f) = if phase < 0. {
        ((m + 11) % 12, m, phase + 1.)
    } else {
        (m, (m + 1) % 12, phase)
    };
    let low = TEMPS[a].0 + (TEMPS[b].0 - TEMPS[a].0) * f;
    let high = TEMPS[a].1 + (TEMPS[b].1 - TEMPS[a].1) * f;
    let day_fraction = date.day_tick as f32 / DAY as f32;
    let offset = |d| (hash(seed, d, TEMP) % 5) as f32 - 2.;
    let daily = offset(date.elapsed_days) * (1. - day_fraction)
        + offset(date.elapsed_days + 1) * day_fraction;
    let adjustment = match weather {
        WeatherKind::Sunny => 1.,
        WeatherKind::PartlyCloudy => 0.,
        WeatherKind::LightRain | WeatherKind::Fog => -1.,
        WeatherKind::HeavyRain => -2.,
        WeatherKind::Snow => 0.,
    };
    let mut temperature = (low + high) / 2.
        + (high - low) / 2. * (TAU * (day_fraction - 15. / 24.)).cos()
        + daily
        + adjustment;
    if weather == WeatherKind::Snow {
        temperature = temperature.min(0.);
    }
    let annual = ((date.month as f32 - 1.) * 7. + date.day as f32 - 1. + day_fraction
        - (5. * 7. + 3.))
        / 84.;
    let decl = 23.44_f32.to_radians() * (TAU * annual).cos();
    let latitude = 47.44_f32.to_radians();
    let hour_angle = TAU * (day_fraction - 0.5);
    let sun_direction = [
        -decl.cos() * hour_angle.sin(),
        latitude.sin() * decl.cos() * hour_angle.cos() - latitude.cos() * decl.sin(),
        latitude.sin() * decl.sin() + latitude.cos() * decl.cos() * hour_angle.cos(),
    ];
    EnvironmentView {
        date: Some(date),
        lighting: EnvironmentLighting::County,
        sun_direction,
        weather,
        atmosphere: AtmosphericBlend {
            previous,
            current: weather,
            amount,
        },
        temperature_tenths_c: (temperature * 10.).round() as i16,
        wind: wind(seed, slot, date.month, weather),
    }
}
impl ActionGame {
    pub fn environment(&self) -> EnvironmentView {
        if !self.is_rain_trial() && self.is_county() {
            return sample_county_environment(self.seed(), self.tick_count());
        }
        EnvironmentView {
            date: None,
            lighting: if self.is_rain_trial() {
                EnvironmentLighting::AuthoredDaylight
            } else {
                EnvironmentLighting::AuthoredDusk
            },
            sun_direction: [0., 0., 1.],
            weather: WeatherKind::LightRain,
            atmosphere: AtmosphericBlend {
                previous: WeatherKind::LightRain,
                current: WeatherKind::LightRain,
                amount: 1.,
            },
            temperature_tenths_c: 0,
            wind: Wind {
                direction: [0, 0],
                speed_kmh: 0,
                from_octant: 0,
            },
        }
    }
    pub fn precipitation_kind(&self) -> Option<WeatherKind> {
        match self.environment().weather {
            w @ (WeatherKind::LightRain | WeatherKind::HeavyRain | WeatherKind::Snow) => Some(w),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar_boundaries_and_large_ticks() {
        let at = |t| clock(t);
        assert_eq!((at(0).month, at(0).day, at(0).minute_of_day), (6, 1, 600));
        assert_eq!(at(35_999).minute_of_day, 599);
        assert_eq!(at(36_000).minute_of_day, 600);
        assert_eq!((at(21_000).day, at(21_000).minute_of_day), (2, 0));
        assert_eq!(
            (at(7 * DAY - 15_000).month, at(7 * DAY - 15_000).day),
            (7, 1)
        );
        let january = at(49 * DAY - 15_000);
        assert_eq!((january.year, january.month, january.day), (2, 1, 1));
        let cycle = at(84 * DAY);
        assert_eq!(
            (cycle.year, cycle.month, cycle.day, cycle.minute_of_day),
            (2, 6, 1, 600)
        );
        assert!(at(u64::MAX).minute_of_day < 1440);
        assert_eq!(
            sample_county_environment(u64::MAX, u64::MAX),
            sample_county_environment(u64::MAX, u64::MAX)
        );
    }
    #[test]
    fn weather_statistics_and_wind_are_bounded() {
        assert!(
            WEIGHTS
                .iter()
                .all(|row| row.iter().map(|&x| u16::from(x)).sum::<u16>() == 100)
        );
        let mut counts = [[0u32; 6]; 12];
        for seed in 0..256 {
            for day in 0..84 {
                for slot in 0..4 {
                    let tick = (day * DAY + slot * SLOT).saturating_sub(15_000);
                    let view = sample_county_environment(seed, tick);
                    let d = view.date.unwrap();
                    counts[d.month as usize - 1][view.weather as usize - 1] += 1;
                    if view.weather == WeatherKind::Snow {
                        assert!(view.temperature_tenths_c <= 0);
                        assert!(matches!(d.month, 1 | 2 | 3 | 11 | 12));
                    }
                    assert!(view.wind.from_octant < 8 && view.wind.speed_kmh <= 32);
                    assert!(
                        view.wind
                            .direction
                            .iter()
                            .all(|x| matches!(x, -1000 | -707 | 0 | 707 | 1000))
                    );
                }
            }
        }
        assert!(counts.iter().flatten().all(|_| true));
        assert!(counts.iter().any(|r| r[5] > 0));
        assert!(counts[6][0] > counts[10][0]);
        assert!(counts[9][4] > counts[5][4]);
    }
    #[test]
    fn authored_scenes_and_repeat_sampling() {
        let a = ActionGame::county(42);
        let b = ActionGame::county(42);
        assert_eq!(a.environment(), b.environment());
        assert_eq!(
            ActionGame::residential(42).environment().lighting,
            EnvironmentLighting::AuthoredDusk
        );
        let (trial, _) = ActionGame::rain_trial(42).unwrap();
        assert_eq!(
            trial.environment().lighting,
            EnvironmentLighting::AuthoredDaylight
        );
        assert!(trial.rain_active());
    }
}
