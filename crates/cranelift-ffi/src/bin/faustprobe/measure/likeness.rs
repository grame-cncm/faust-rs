//! `--describe` with `--compare` or `--ref`: the descriptors of the render
//! against those of the reference, read on the same window with the same
//! settings, and what `--describe-tolerance` makes of their differences.

use cranelift_ffi::probe::describe_diff::{Limit, Tolerances, difference, floor_of, largest};
use cranelift_ffi::probe::number::NumberFormat;

use super::{Measured, Measures, Reading, of_output};
use crate::cli::Args;
use crate::report::json_number;

/// How far under the reference a level is read, dB, without `--describe-floor`.
const FLOOR: f64 = 60.0;

/// `--describe-tolerance` and `--describe-floor`.
pub(super) struct Judgement {
    tolerances: Option<Tolerances>,
    /// How far under the reference the levels are read, dB.
    below: f64,
}

impl Judgement {
    /// Parses the two options, against the readings that will be compared.
    pub(super) fn prepare(args: &Args, readings: &[Reading]) -> Result<Self, String> {
        for (flag, given) in [
            ("--describe-tolerance", args.describe_tolerance.is_some()),
            ("--describe-floor", args.describe_floor.is_some()),
        ] {
            if given && args.compare.is_none() && args.reference.is_none() {
                return Err(format!(
                    "{flag} is for the descriptors of two renders: it needs --compare or --ref"
                ));
            }
        }
        if args
            .describe_floor
            .is_some_and(|db| !(db.is_finite() && db >= 0.0))
        {
            return Err("--describe-floor must be a non-negative number of dB".to_owned());
        }
        let asked: Vec<_> = readings.iter().map(|r| r.descriptor).collect();
        Ok(Self {
            tolerances: args
                .describe_tolerance
                .as_deref()
                .map(|text| Tolerances::parse(text, &asked))
                .transpose()?,
            below: args.describe_floor.unwrap_or(FLOOR),
        })
    }
}

/// A reading on the render and on the reference.
struct Pair {
    reading: Reading,
    value: f64,
    reference: f64,
    /// `None` when the two are the same.
    diff: Option<f64>,
    limit: Option<Limit>,
}

impl Pair {
    /// Whether it is within its tolerance; `None` without one.
    fn agrees(&self) -> Option<bool> {
        let limit = self.limit?.around(self.reference);
        Some(self.diff.is_none_or(|diff| diff.abs() <= limit))
    }
}

/// A followed reading: how far apart the two renders are over the stretches.
struct InTime {
    reading: Reading,
    /// The RMS of the differences, the largest and the start of its stretch,
    /// seconds; `None` when every stretch has the same value.
    apart: Option<(f64, f64, f64)>,
}

/// The descriptors of a render against those of its reference.
pub(crate) struct Likeness {
    pairs: Vec<Pair>,
    followed: Vec<InTime>,
    /// The level under which levels are not told apart, dB.
    floor: Option<f64>,
}

impl Measures {
    /// Compares what was `measured` on a render with the same on the window
    /// `reference`, at the point `point` of a sweep; `None` without
    /// `--describe`. What is read of an output that `outputs` leaves out is not
    /// compared.
    pub(crate) fn against(
        &self,
        measured: &Measured,
        reference: &[Vec<f64>],
        point: usize,
        outputs: Option<&[usize]>,
    ) -> Option<Likeness> {
        if self.descriptors.is_empty() {
            return None;
        }
        let floor = floor_of(reference, self.judgement.below);
        let (described, followed) = self.read(reference, point);
        let pairs = self
            .readings
            .iter()
            .zip(measured.described.iter().zip(described))
            .filter(|(reading, _)| reading.is_compared(outputs))
            .map(|(reading, (value, reference))| Pair {
                reading: *reading,
                value: *value,
                reference,
                diff: difference(reading.descriptor, *value, reference, floor),
                limit: self
                    .judgement
                    .tolerances
                    .as_ref()
                    .and_then(|t| t.of(reading.descriptor)),
            })
            .collect();
        let followed = measured
            .followed
            .iter()
            .zip(&followed)
            .map(|((output, here), (_, there))| {
                let reading = Reading {
                    descriptor: here.descriptor,
                    output: *output,
                };
                let (places, diffs): (Vec<usize>, Vec<Option<f64>>) = here
                    .values
                    .iter()
                    .zip(&there.values)
                    .enumerate()
                    .filter_map(|(k, (a, b))| Some((k, ((*a)?, (*b)?))))
                    .map(|(k, (a, b))| (k, difference(reading.descriptor, a, b, floor)))
                    .unzip();
                let apart = diffs.iter().any(Option::is_some).then(|| {
                    let diffs: Vec<f64> = diffs.iter().map(|d| d.unwrap_or(0.0)).collect();
                    let squares = diffs.iter().map(|d| d * d).sum::<f64>();
                    let (at, most) = largest(&diffs).unwrap_or((0, 0.0));
                    let rms = (squares / diffs.len() as f64).sqrt();
                    (rms, most, self.start_of(places[at]))
                });
                InTime { reading, apart }
            })
            .filter(|f| f.reading.is_compared(outputs))
            .collect();
        Some(Likeness {
            pairs,
            followed,
            floor,
        })
    }

    /// Whether `--describe-tolerance` judges the descriptors.
    pub(crate) fn judges(&self) -> bool {
        self.judgement.tolerances.is_some()
    }

    /// The line that says within what the descriptors are compared: `floor` is
    /// that of a render, `None` before the rows of a sweep, whose references
    /// have each their own.
    pub(crate) fn likeness_heading(
        &self,
        likeness: Option<&Likeness>,
        fmt: &NumberFormat,
    ) -> Option<String> {
        if self.descriptors.is_empty() {
            return None;
        }
        let tolerance = self.judgement.tolerances.as_ref().map_or_else(
            || "no tolerance given".to_owned(),
            |t| format!("tolerance {t}"),
        );
        let down_to = match likeness {
            None => Some(format!("{} dB below the reference", self.judgement.below)),
            Some(likeness) => likeness.floor.map(|db| format!("{} dB", fmt.computed(db))),
        };
        let levels = down_to
            .filter(|_| self.descriptors.iter().any(|d| d.is_level()))
            .map_or_else(String::new, |db| format!(", levels read down to {db}"));
        Some(format!("# compare describe: {tolerance}{levels}"))
    }

    /// The columns a comparison adds to a sweep's rows.
    pub(crate) fn likeness_header(&self, outputs: Option<&[usize]>) -> Vec<String> {
        self.readings
            .iter()
            .filter(|reading| reading.is_compared(outputs))
            .map(|reading| format!("{}_diff", reading.column()))
            .collect()
    }

    /// The `# compare` lines of one render's descriptors.
    pub(crate) fn likeness_lines(&self, likeness: &Likeness, fmt: &NumberFormat) -> Vec<String> {
        let mut lines: Vec<String> = self
            .likeness_heading(Some(likeness), fmt)
            .into_iter()
            .collect();
        for output in self.groups() {
            for pair in likeness.pairs.iter().filter(|p| p.reading.output == output) {
                let Reading { descriptor, .. } = pair.reading;
                let unit = descriptor.unit();
                let value = fmt.computed(pair.value);
                let apart = match pair.diff {
                    None => ", identical".to_owned(),
                    Some(diff) => format!(
                        " vs {}, diff={}{unit}",
                        fmt.computed(pair.reference),
                        fmt.computed(diff)
                    ),
                };
                let verdict = match pair.agrees() {
                    _ if pair.diff.is_none() || !self.judges() => "",
                    None => ", no tolerance given",
                    Some(true) => ", within tolerance",
                    Some(false) => ", beyond tolerance",
                };
                let place =
                    output.map_or_else(|| ": ".to_owned(), |_| format!(" {}", of_output(output)));
                lines.push(format!(
                    "# compare describe{place}{descriptor}={value}{apart}{verdict}"
                ));
            }
        }
        for InTime { reading, apart } in &likeness.followed {
            let unit = reading.descriptor.unit();
            lines.push(match apart {
                None => format!("# compare every {reading}: identical"),
                Some((rms, most, at)) => format!(
                    "# compare every {reading}: rms={}{unit}, max={}{unit} at {at}",
                    fmt.computed(*rms),
                    fmt.computed(*most)
                ),
            });
        }
        lines
    }

    /// After a sweep's rows: the largest difference of each reading, and the
    /// row that has it.
    pub(crate) fn likeness_summary(&self, all: &[Likeness], fmt: &NumberFormat) -> Vec<String> {
        let Some(first) = all.first() else {
            return Vec::new();
        };
        if all.iter().flat_map(|l| &l.pairs).all(|p| p.diff.is_none()) {
            return vec!["# compare describe: identical at every point".to_owned()];
        }
        (0..first.pairs.len())
            .filter_map(|place| {
                let diffs: Vec<f64> = all
                    .iter()
                    .map(|l| l.pairs[place].diff.unwrap_or(0.0))
                    .collect();
                let (row, most) = largest(&diffs)?;
                let reading = first.pairs[place].reading;
                Some(format!(
                    "# compare describe: largest diff of {}={}{} at row {}",
                    reading.column(),
                    fmt.computed(most),
                    reading.descriptor.unit(),
                    row + 1
                ))
            })
            .collect()
    }
}

impl Likeness {
    /// The fields [`Measures::likeness_header`] names.
    pub(crate) fn row(&self, fmt: &NumberFormat) -> Vec<String> {
        let diffs = self.pairs.iter().map(|p| p.diff.unwrap_or(0.0));
        diffs.map(|diff| fmt.computed(diff)).collect()
    }

    /// The first reading beyond its tolerance, with both values.
    pub(crate) fn first_beyond(&self, fmt: &NumberFormat) -> Option<String> {
        let pair = self.pairs.iter().find(|p| p.agrees() == Some(false))?;
        let place = pair
            .reading
            .output
            .map_or_else(String::new, |ch| format!(", out{ch}"));
        Some(format!(
            "{}{place}: {} vs {}",
            pair.reading.descriptor,
            fmt.computed(pair.value),
            fmt.computed(pair.reference)
        ))
    }

    /// Adds to the `compare` object of a render's JSON entry the readings
    /// compared, the floor, and those followed in time.
    pub(crate) fn json_into(&self, compare: &mut serde_json::Value) {
        let named = |reading: &Reading| {
            let mut entry = serde_json::Map::new();
            entry.insert("name".to_owned(), reading.descriptor.to_string().into());
            entry.insert("output".to_owned(), serde_json::json!(reading.output));
            let unit = reading.descriptor.unit().symbol();
            entry.insert("unit".to_owned(), serde_json::json!(unit));
            entry
        };
        let pairs = self.pairs.iter().map(|pair| {
            let mut entry = named(&pair.reading);
            entry.insert("value".to_owned(), json_number(pair.value));
            entry.insert("reference".to_owned(), json_number(pair.reference));
            entry.insert("diff".to_owned(), json_number(pair.diff.unwrap_or(0.0)));
            let limit = pair.limit.map(|limit| limit.around(pair.reference));
            entry.insert(
                "tolerance".to_owned(),
                limit.map_or(serde_json::Value::Null, json_number),
            );
            entry.insert("agrees".to_owned(), serde_json::json!(pair.agrees()));
            serde_json::Value::Object(entry)
        });
        compare["describe"] = pairs.collect();
        compare["describe_floor"] = self.floor.map_or(serde_json::Value::Null, json_number);
        if !self.followed.is_empty() {
            let followed = self.followed.iter().map(|f| {
                let mut entry = named(&f.reading);
                let (rms, most, at) = f.apart.unwrap_or_default();
                entry.insert("rms".to_owned(), json_number(rms));
                entry.insert("max".to_owned(), json_number(most));
                entry.insert("max_at".to_owned(), json_number(at));
                serde_json::Value::Object(entry)
            });
            compare["describe_every"] = followed.collect();
        }
    }
}
