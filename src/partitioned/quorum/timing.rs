//! Native stage timings and measured work estimates for a bounded status window.

use super::*;

pub(super) const MIN_SAMPLES: usize = 5;
const HISTORY_WINDOW: u64 = 32;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(super) struct NativeTiming {
    pub(super) hydrate_millis: u64,
    pub(super) analyze_millis: u64,
    pub(super) replicate_millis: u64,
}

impl NativeTiming {
    pub(super) fn total(self) -> u64 {
        self.hydrate_millis
            .saturating_add(self.analyze_millis)
            .saturating_add(self.replicate_millis)
            .max(1)
    }
}

pub(super) fn elapsed_millis(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[derive(Default, Serialize)]
pub(super) struct WorkEstimate {
    samples: usize,
    estimated_partitions: u64,
    unestimated_partitions: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    serial_p50_millis: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    serial_p90_millis: Option<u64>,
    #[serde(skip)]
    medians: [Option<u64>; 2],
}

impl WorkEstimate {
    pub(super) fn median_for(&self, profile: &WorkProfile) -> Option<u64> {
        self.medians[usize::from(profile.light())]
    }
}

#[derive(Default)]
struct WorkClass {
    times: Vec<u64>,
    unfinished: u64,
}

fn estimate(rows: &[Progress], history: &[(WorkProfile, NativeTiming)]) -> WorkEstimate {
    let mut classes = [WorkClass::default(), WorkClass::default()];
    let mut output = WorkEstimate::default();
    for (profile, timing) in history {
        classes[usize::from(profile.light())]
            .times
            .push(timing.total());
    }
    for row in rows {
        let Some(profile) = &row.work else {
            output.unestimated_partitions += u64::from(row.status != "published");
            continue;
        };
        let class = &mut classes[usize::from(profile.light())];
        if let Some(timing) = row.timing {
            class.times.push(timing.total());
        } else if row.status != "published" {
            class.unfinished += 1;
        }
    }
    let (mut p50, mut p90) = (0_u64, 0_u64);
    for (index, class) in classes.iter_mut().enumerate() {
        let samples = class.times.len();
        output.samples += samples;
        if samples < MIN_SAMPLES {
            output.unestimated_partitions += class.unfinished;
            continue;
        }
        class.times.sort_unstable();
        let quantile = |percent: usize| class.times[(samples * percent).div_ceil(100) - 1];
        let median = quantile(50);
        output.medians[index] = Some(median);
        output.estimated_partitions += class.unfinished;
        p50 = p50.saturating_add(median.saturating_mul(class.unfinished));
        p90 = p90.saturating_add(quantile(90).saturating_mul(class.unfinished));
    }
    if output.estimated_partitions > 0 {
        output.serial_p50_millis = Some(p50);
        output.serial_p90_millis = Some(p90);
    }
    output
}

impl Coordinator {
    pub(super) fn append_native_timing(
        &self,
        window: &mut ProgressWindow,
        after: u64,
    ) -> Result<()> {
        self.read_native_timings(&mut window.partitions, None)?;
        let mut result = estimate(&window.partitions, &[]);
        if after > 0 && result.unestimated_partitions > 0 {
            let start = after.saturating_sub(HISTORY_WINDOW);
            let partitions: Vec<_> = (start + 1..=after).collect();
            let mut history = Vec::new();
            for group in partitions.chunks(16) {
                let timing_keys: Vec<_> = group
                    .iter()
                    .map(|&partition| self.partition_key(partition, "native-timing"))
                    .collect();
                let profile_keys: Vec<_> = group
                    .iter()
                    .zip(self.store.get_many::<NativeTiming>(&timing_keys)?)
                    .filter_map(|(&partition, timing)| {
                        timing.map(|timing| (self.partition_key(partition, "work-profile"), timing))
                    })
                    .collect();
                if !profile_keys.is_empty() {
                    let (keys, timings): (Vec<_>, Vec<_>) = profile_keys.into_iter().unzip();
                    history.extend(
                        self.store
                            .get_many::<WorkProfile>(&keys)?
                            .into_iter()
                            .zip(timings)
                            .filter_map(|(profile, timing)| {
                                profile.map(|profile| (profile, timing))
                            }),
                    );
                }
            }
            result = estimate(&window.partitions, &history);
        }
        window.estimate = Some(result);
        Ok(())
    }

    pub(super) fn read_native_timings(
        &self,
        rows: &mut [Progress],
        revision: Option<i64>,
    ) -> Result<()> {
        let mut completed: Vec<_> = rows.iter_mut().filter(|row| row.status == "published").collect();
        for group in completed.chunks_mut(16) {
            let keys: Vec<_> = group
                .iter()
                .map(|row| self.partition_key(row.partition, "native-timing"))
                .collect();
            for (row, timing) in group.iter_mut().zip(self.store.get_many_at(&keys, revision)?) {
                row.timing = timing;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_only_classes_with_measured_samples() {
        let row = |light, timing: Option<u64>| Progress {
            partition: 1,
            status: if timing.is_some() {
                "published"
            } else {
                "ready"
            },
            metrics: None,
            work: Some(WorkProfile {
                occurrences: 1,
                source_bytes: 9 << 20,
                largest_source: if light { 1 } else { 9 << 20 },
            }),
            timing: timing.map(|analyze_millis| NativeTiming {
                hydrate_millis: 1,
                analyze_millis,
                replicate_millis: 1,
            }),
        };
        let mut rows: Vec<_> = (1..=5).map(|millis| row(true, Some(millis))).collect();
        rows.extend([row(true, None), row(true, None), row(false, None)]);
        let result = estimate(&rows, &[]);
        assert_eq!(result.samples, 5);
        assert_eq!(result.estimated_partitions, 2);
        assert_eq!(result.unestimated_partitions, 1);
        assert_eq!(result.serial_p50_millis, Some(10));
        assert_eq!(result.serial_p90_millis, Some(14));
        assert_eq!(result.median_for(rows[5].work.as_ref().unwrap()), Some(5));
        assert_eq!(result.median_for(rows[7].work.as_ref().unwrap()), None);
        let history: Vec<_> = rows
            .drain(..5)
            .map(|row| (row.work.unwrap(), row.timing.unwrap()))
            .collect();
        let later_window = estimate(&rows, &history);
        assert_eq!(later_window.samples, 5);
        assert_eq!(later_window.unestimated_partitions, 1);
        assert_eq!(later_window.serial_p50_millis, Some(10));
    }
}
