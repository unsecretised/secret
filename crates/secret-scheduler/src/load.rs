//! How busy the machine is.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sysinfo::System;

/// Percentages from 0 to 100. `None` where it cannot be read.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Load {
    pub gpu: Option<f64>,
    pub memory: Option<f64>,
    pub cpu: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Highest,
    Gpu,
    Memory,
    Cpu,
}

impl Metric {
    pub fn parse(s: &str) -> Option<Metric> {
        Some(match s {
            "highest" => Metric::Highest,
            "gpu" => Metric::Gpu,
            "memory" => Metric::Memory,
            "cpu" => Metric::Cpu,
            _ => return None,
        })
    }
}

impl Load {
    pub fn by(&self, metric: Metric) -> Option<f64> {
        match metric {
            // Any one of them can be the bottleneck, so all must be known.
            Metric::Highest => Some(self.gpu?.max(self.memory?).max(self.cpu?)),
            Metric::Gpu => self.gpu,
            Metric::Memory => self.memory,
            Metric::Cpu => self.cpu,
        }
    }
}

pub trait LoadSource: Send + Sync + 'static {
    /// May block for a few milliseconds.
    fn sample(&self) -> Load;
}

/// Averages over a short window.
#[derive(Default)]
pub struct Smoother(VecDeque<(Instant, Load)>);

impl Smoother {
    pub fn push(&mut self, now: Instant, load: Load, window: Duration) {
        self.0.push_back((now, load));
        while self.0.front().is_some_and(|(t, _)| now - *t > window) {
            self.0.pop_front();
        }
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Of what was read after `since`, or of everything. `None` for a reading
    /// that is missing from any sample.
    pub fn average(&self, since: Option<Instant>) -> Load {
        let mean = |pick: fn(&Load) -> Option<f64>| {
            let recent = self.0.iter().filter(|(t, _)| since.is_none_or(|s| *t > s));
            let values: Option<Vec<f64>> = recent.map(|(_, l)| pick(l)).collect();
            values
                .filter(|v| !v.is_empty())
                .map(|v| v.iter().sum::<f64>() / v.len() as f64)
        };
        Load {
            gpu: mean(|l| l.gpu),
            memory: mean(|l| l.memory),
            cpu: mean(|l| l.cpu),
        }
    }
}

/// This machine's own readings.
/// Holds `None` if the system refuses to be read.
pub struct SystemLoad(Mutex<Option<System>>);

impl Default for SystemLoad {
    fn default() -> Self {
        let mut system = System::new().ok();
        if let Some(system) = &mut system {
            // CPU use is measured between two refreshes.
            system.refresh_cpu_usage();
        }
        SystemLoad(Mutex::new(system))
    }
}

impl LoadSource for SystemLoad {
    fn sample(&self) -> Load {
        let mut system = self.0.lock().expect("no panics while held");
        let system = system.as_mut().map(|system| {
            system.refresh_cpu_usage();
            system.refresh_memory();
            &*system
        });
        Load {
            gpu: platform::gpu(),
            memory: platform::memory().or_else(|| {
                let (free, total) = system.map(|s| (s.available_memory(), s.total_memory()))?;
                (total > 0).then(|| 100.0 - free as f64 / total as f64 * 100.0)
            }),
            cpu: system.map(|s| f64::from(s.global_cpu_usage()).clamp(0.0, 100.0)),
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::process::Command;

    fn output(program: &str, args: &[&str]) -> Option<String> {
        let output = Command::new(program).args(args).output().ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// From the graphics driver's own statistics. Needs no special rights.
    pub fn gpu() -> Option<f64> {
        let args = ["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"];
        super::parse_gpu(&output("/usr/sbin/ioreg", &args)?)
    }

    /// The system's own measure of memory pressure, given as percent free.
    pub fn memory() -> Option<f64> {
        let args = ["-n", "kern.memorystatus_level"];
        let free: f64 = output("/usr/sbin/sysctl", &args)?.trim().parse().ok()?;
        (0.0..=100.0).contains(&free).then_some(100.0 - free)
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub fn gpu() -> Option<f64> {
        None
    }
    pub fn memory() -> Option<f64> {
        None
    }
}

/// The busiest GPU, if there are several.
#[cfg(any(target_os = "macos", test))]
fn parse_gpu(text: &str) -> Option<f64> {
    text.split("\"Device Utilization %\"=")
        .skip(1)
        .filter_map(|rest| {
            let digits = rest.split(|c: char| !c.is_ascii_digit()).next()?;
            digits.parse::<f64>().ok()
        })
        .reduce(f64::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_highest_reading_counts_and_gaps_are_not_guessed() {
        let load = Load {
            gpu: Some(10.0),
            memory: Some(79.0),
            cpu: Some(30.0),
        };
        assert_eq!(load.by(Metric::Highest), Some(79.0));
        assert_eq!(load.by(Metric::Gpu), Some(10.0));
        assert_eq!(Load { gpu: None, ..load }.by(Metric::Highest), None);
        assert_eq!(
            parse_gpu(r#"{"Device Utilization %"=7,"x"=9} {"Device Utilization %"=42}"#),
            Some(42.0)
        );
        assert_eq!(parse_gpu("nothing"), None);
    }

    #[test]
    fn old_samples_leave_the_average() {
        let mut smoother = Smoother::default();
        assert_eq!(smoother.average(None), Load::default());
        let start = Instant::now();
        for (second, cpu) in [(0, 100.0), (4, 20.0), (8, 40.0)] {
            let load = Load {
                cpu: Some(cpu),
                ..Load::default()
            };
            smoother.push(
                start + Duration::from_secs(second),
                load,
                Duration::from_secs(5),
            );
        }
        assert_eq!(smoother.average(None).cpu, Some(30.0));
        let since = |second| smoother.average(Some(start + Duration::from_secs(second)));
        assert_eq!(since(4).cpu, Some(40.0), "a chat started at 4");
        assert_eq!(since(8).cpu, None, "nothing is known yet");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_can_be_read() {
        let source = SystemLoad::default();
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        let load = source.sample();
        println!("{load:?}");
        assert!(
            load.memory.is_some_and(|m| m > 1.0 && m <= 100.0),
            "{load:?}"
        );
        assert!(load.cpu.is_some(), "{load:?}");
        // Virtual machines, as used for CI, may not report a GPU.
        assert!(
            load.gpu.is_none_or(|g| (0.0..=100.0).contains(&g)),
            "{load:?}"
        );
    }
}
