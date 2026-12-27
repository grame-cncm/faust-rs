//! How far the descriptors of two renders are apart (`--describe` with
//! `--compare` or `--ref`), and within what tolerance they agree.
//!
//! Samples say whether a refactoring changed anything. They say nothing of two
//! oscillators that drifted apart, or of a chaotic loop: there two right programs
//! differ sample by sample and sound the same. Their descriptors are compared
//! instead, each in its own unit.
//!
//! # The floor
//! A band that is nearly empty moves by decibels that nobody hears. Before the
//! subtraction, a **level** ([`Descriptor::is_level`]) is raised to a floor, a
//! number of dB under the loudest output of the reference ([`floor_of`]). A
//! ratio (`sustain`, `width`, `noise`, ...) and every other unit are compared as
//! they are.

use std::fmt;

use super::describe::{Descriptor, parse_descriptors};

/// What a descriptor is measured in; so is a difference of two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Decibels,
    Hertz,
    Seconds,
    Cents,
    Asper,
    Acum,
    /// None: `clarity`.
    Plain,
}

impl Unit {
    /// Its symbol; `None` without a unit.
    #[must_use]
    pub fn symbol(self) -> Option<&'static str> {
        match self {
            Self::Decibels => Some("dB"),
            Self::Hertz => Some("Hz"),
            Self::Seconds => Some("s"),
            Self::Cents => Some("cents"),
            Self::Asper => Some("asper"),
            Self::Acum => Some("acum"),
            Self::Plain => None,
        }
    }
}

/// The symbol after a number: a space before it, nothing without a unit.
impl fmt::Display for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.symbol()
            .map_or(Ok(()), |symbol| write!(f, " {symbol}"))
    }
}

impl Descriptor {
    /// What it is measured in.
    #[must_use]
    pub fn unit(self) -> Unit {
        match self {
            Self::Loudness
            | Self::Sustain(_)
            | Self::Width(_)
            | Self::Band(..)
            | Self::Click(_)
            | Self::Noise(_)
            | Self::NoiseBand(..)
            | Self::Tremolo(_)
            | Self::Lufs
            | Self::LufsMomentary
            | Self::LufsShort
            | Self::Lra
            | Self::SamplePeak
            | Self::TruePeak => Unit::Decibels,
            Self::Centroid(_) | Self::VibratoRate(_) | Self::TremoloRate(_) => Unit::Hertz,
            Self::Attack | Self::Decay(_) | Self::T60(..) | Self::ClickAt(_) => Unit::Seconds,
            Self::Pitch(_) | Self::Vibrato(_) => Unit::Cents,
            Self::Roughness(_) => Unit::Asper,
            Self::Sharpness(_) => Unit::Acum,
            Self::Clarity(_) => Unit::Plain,
        }
    }

    /// Whether it is a level, which the floor raises, and not a ratio.
    #[must_use]
    pub fn is_level(self) -> bool {
        matches!(
            self,
            Self::Loudness
                | Self::Band(..)
                | Self::NoiseBand(..)
                | Self::Lufs
                | Self::LufsMomentary
                | Self::LufsShort
                | Self::SamplePeak
                | Self::TruePeak
        )
    }
}

/// The floor of the levels, dB: `below` under the mean square of the loudest
/// output of `reference`; `None` when it is silent.
#[must_use]
pub fn floor_of(reference: &[Vec<f64>], below: f64) -> Option<f64> {
    let loudest = reference
        .iter()
        .map(|c| c.iter().map(|x| x * x).sum::<f64>() / c.len() as f64)
        .fold(0.0, f64::max);
    (loudest > 0.0).then(|| 10.0 * loudest.log10() - below)
}

/// The value of `descriptor` on a render less that on its reference, levels
/// raised to `floor`: `None` when the two are the same, infinite when one alone
/// is no number or no finite one.
#[must_use]
pub fn difference(
    descriptor: Descriptor,
    value: f64,
    reference: f64,
    floor: Option<f64>,
) -> Option<f64> {
    if value == reference || (value.is_nan() && reference.is_nan()) {
        return None;
    }
    let raised = |level: f64| match floor {
        Some(floor) if descriptor.is_level() && level < floor => floor,
        _ => level,
    };
    let diff = raised(value) - raised(reference);
    Some(if diff.is_finite() {
        diff
    } else {
        f64::INFINITY
    })
}

/// The largest magnitude of `diffs`, and the first that has it within 1e-6:
/// what a constant difference varies by is rounding, and says nothing of where.
/// `None` without a difference.
#[must_use]
pub fn largest(diffs: &[f64]) -> Option<(usize, f64)> {
    let most = diffs.iter().map(|d| d.abs()).reduce(f64::max)?;
    diffs
        .iter()
        .position(|d| d.abs() == most || most - d.abs() <= 1e-6)
        .map(|at| (at, most))
}

/// How far a descriptor may be from the reference's and still agree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Limit {
    /// In its unit.
    Absolute(f64),
    /// In percent of the reference's value.
    Percent(f64),
}

impl Limit {
    /// The largest difference admitted from a `reference`, in its unit.
    #[must_use]
    pub fn around(self, reference: f64) -> f64 {
        match self {
            Self::Absolute(limit) => limit,
            Self::Percent(percent) => percent / 100.0 * reference.abs(),
        }
    }
}

/// What an item of `--describe-tolerance` is for, the more precise winning.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Scope {
    /// Every descriptor in dB.
    Decibels,
    /// Those of a name: `band`.
    Name(&'static str, Unit),
    /// One: `band:1000`.
    One(Descriptor),
}

impl Scope {
    fn holds(self, descriptor: Descriptor) -> bool {
        match self {
            Self::Decibels => descriptor.unit() == Unit::Decibels,
            Self::Name(name, _) => descriptor.name() == name,
            Self::One(one) => descriptor == one,
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decibels => Ok(()),
            Self::Name(name, _) => write!(f, "{name}="),
            Self::One(descriptor) => write!(f, "{descriptor}="),
        }
    }
}

/// `--describe-tolerance`, against the descriptors asked.
#[derive(Debug, Clone, PartialEq)]
pub struct Tolerances {
    items: Vec<(Scope, Limit)>,
}

impl Tolerances {
    /// Parses a list of `VALUE`, `NAME=VALUE` and `NAME=VALUE%`, where a name is
    /// that of some of the descriptors `asked` (`band`) or of one (`band:1000`).
    ///
    /// # Errors
    /// An item that is none of the three, a value that is not a non-negative
    /// number, a name that is not asked or given twice, a value alone when no
    /// descriptor in dB is asked, or a percentage of dB or cents.
    pub fn parse(text: &str, asked: &[Descriptor]) -> Result<Self, String> {
        let mut items: Vec<(Scope, Limit)> = Vec::new();
        for item in text.split(',').map(str::trim) {
            let (scope, unit, value) = match item.split_once('=') {
                None => {
                    if !asked.iter().any(|d| d.unit() == Unit::Decibels) {
                        return Err(format!(
                            "--describe-tolerance `{item}` is for the descriptors in dB; none is \
                             asked: NAME=VALUE gives that of another"
                        ));
                    }
                    (Scope::Decibels, Unit::Decibels, item)
                }
                Some((name, value)) => {
                    let scope = scope_of(name.trim(), asked).ok_or_else(|| {
                        format!(
                            "--describe-tolerance `{item}`: --describe asks no `{}`",
                            name.trim()
                        )
                    })?;
                    let unit = match scope {
                        Scope::Name(_, unit) => unit,
                        Scope::One(descriptor) => descriptor.unit(),
                        Scope::Decibels => Unit::Decibels,
                    };
                    (scope, unit, value.trim())
                }
            };
            let (number, percent) = match value.strip_suffix('%') {
                Some(number) => (number.trim(), true),
                None => (value, false),
            };
            let number = number
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .ok_or_else(|| {
                    format!(
                        "--describe-tolerance `{item}`: expected VALUE (dB), NAME=VALUE or \
                         NAME=VALUE%, a value being a non-negative number"
                    )
                })?;
            if percent && matches!(unit, Unit::Decibels | Unit::Cents) {
                return Err(format!(
                    "--describe-tolerance `{item}`: a value in{unit} is a ratio already: give its \
                     tolerance in{unit}"
                ));
            }
            if items.iter().any(|(other, _)| *other == scope) {
                return Err(format!(
                    "--describe-tolerance `{text}`: `{item}` is given a tolerance twice"
                ));
            }
            let limit = if percent {
                Limit::Percent(number)
            } else {
                Limit::Absolute(number)
            };
            items.push((scope, limit));
        }
        Ok(Self { items })
    }

    /// The tolerance of `descriptor`: its own, else that of its name, else that of
    /// the dB.
    #[must_use]
    pub fn of(&self, descriptor: Descriptor) -> Option<Limit> {
        let precision = |scope: &Scope| match scope {
            Scope::Decibels => 0,
            Scope::Name(..) => 1,
            Scope::One(_) => 2,
        };
        self.items
            .iter()
            .filter(|(scope, _)| scope.holds(descriptor))
            .max_by_key(|(scope, _)| precision(scope))
            .map(|(_, limit)| *limit)
    }
}

/// `0.2 dB, centroid=1%`.
impl fmt::Display for Tolerances {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (place, (scope, limit)) in self.items.iter().enumerate() {
            let unit = match scope {
                Scope::Decibels => Unit::Decibels,
                Scope::Name(_, unit) => *unit,
                Scope::One(descriptor) => descriptor.unit(),
            };
            if place > 0 {
                f.write_str(", ")?;
            }
            match limit {
                Limit::Absolute(value) => write!(f, "{scope}{value}{unit}")?,
                Limit::Percent(value) => write!(f, "{scope}{value}%")?,
            }
        }
        Ok(())
    }
}

/// The descriptors of `asked` that `name` names: with a parameter one of them,
/// without one all those of that name.
fn scope_of(name: &str, asked: &[Descriptor]) -> Option<Scope> {
    if name.contains(':') {
        let named = parse_descriptors(name).ok()?;
        let one = asked.iter().find(|d| named.len() == 1 && **d == named[0])?;
        return Some(Scope::One(*one));
    }
    let one = asked.iter().find(|d| d.name() == name)?;
    Some(Scope::Name(one.name(), one.unit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(text: &str) -> Vec<Descriptor> {
        parse_descriptors(text).unwrap()
    }

    #[test]
    fn the_most_precise_tolerance_wins() {
        let asked = list("band:1000,band:2000,loudness,centroid,centroid:0..1,clarity,decay");
        let all = Tolerances::parse("band:1000=0.5, 0.2, centroid=1%,band=0.3,decay=0.1", &asked)
            .unwrap();
        let of = |place: usize| all.of(asked[place]);
        assert_eq!(of(0), Some(Limit::Absolute(0.5)));
        assert_eq!(of(1), Some(Limit::Absolute(0.3)));
        assert_eq!(of(2), Some(Limit::Absolute(0.2)));
        assert_eq!(of(3), Some(Limit::Percent(1.0)));
        assert_eq!(of(4), Some(Limit::Percent(1.0)));
        assert_eq!(of(5), None);
        assert_eq!(of(6), Some(Limit::Absolute(0.1)));
        assert_eq!(
            all.to_string(),
            "band:1000=0.5 dB, 0.2 dB, centroid=1%, band=0.3 dB, decay=0.1 s"
        );
        assert_eq!(Limit::Percent(1.0).around(-2000.0), 20.0);
    }

    #[test]
    fn a_tolerance_that_would_judge_nothing_is_refused() {
        let asked = list("band:1000,centroid,pitch");
        for text in [
            "",
            "x",
            "-0.2",
            "inf",
            "nan",
            "0.2,",
            "0.2,0.3",
            "0.2%",
            "band=1%",
            "pitch=1%",
            "band=0.1,band=0.2",
            "band:1000=1,band:1000=2",
            "loudness=1",
            "band:2000=1",
            "bands=1",
            "centroid=",
            "centroid=5Hz",
            "=1",
        ] {
            assert!(
                Tolerances::parse(text, &asked).is_err(),
                "`{text}` accepted"
            );
        }
        assert!(Tolerances::parse("0.2", &list("centroid")).is_err());
    }

    #[test]
    fn levels_are_raised_to_the_floor_and_ratios_are_not() {
        let floor = floor_of(&[vec![0.1; 100], vec![1.0, -1.0]], 60.0).unwrap();
        assert!((floor + 60.0).abs() < 1e-12, "{floor}");
        assert_eq!(floor_of(&[vec![0.0; 100]], 60.0), None);
        let [band, width] = [list("band:1000")[0], list("width")[0]];
        let diff = |d, a, b| difference(d, a, b, Some(-60.0));
        assert_eq!(diff(band, -10.0, -12.0), Some(2.0));
        assert_eq!(diff(band, -80.0, -95.0), Some(0.0));
        assert_eq!(diff(band, -50.0, f64::NEG_INFINITY), Some(10.0));
        assert_eq!(diff(band, f64::NEG_INFINITY, f64::NEG_INFINITY), None);
        assert_eq!(diff(width, -80.0, -95.0), Some(15.0));
        assert_eq!(diff(width, f64::NEG_INFINITY, -95.0), Some(f64::INFINITY));
        assert_eq!(diff(band, f64::NAN, -10.0), Some(f64::INFINITY));
        assert_eq!(diff(band, f64::NAN, f64::NAN), None);
        assert_eq!(
            difference(band, -50.0, f64::NEG_INFINITY, None),
            Some(f64::INFINITY)
        );
    }

    #[test]
    fn the_largest_difference_is_where_it_first_is() {
        assert_eq!(largest(&[]), None);
        assert_eq!(largest(&[0.1, -3.0, 3.000_000_1]), Some((1, 3.000_000_1)));
        assert_eq!(
            largest(&[0.0, f64::INFINITY, 1.0]),
            Some((1, f64::INFINITY))
        );
    }
}
