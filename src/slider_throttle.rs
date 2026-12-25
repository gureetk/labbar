use std::time::Duration;

use tokio::time::Instant;

use crate::state::Slider;

const WRITE_INTERVAL: Duration = Duration::from_millis(50);

/// Limits how often a slider that is being dragged writes to the system.
///
/// Only the latest value of each slider is kept. The deadline is set by the first value and not
/// moved by later ones, so a steady drag still writes every 50 ms.
#[derive(Debug, Default)]
pub struct SliderThrottle {
    waiting: Vec<(Slider, f32)>,
    deadline: Option<Instant>,
}

impl SliderThrottle {
    pub fn queue(&mut self, slider: Slider, value: f32, now: Instant) {
        self.waiting.retain(|(queued, _)| *queued != slider);
        self.waiting.push((slider, value));
        self.deadline.get_or_insert(now + WRITE_INTERVAL);
    }

    /// Drops the waiting value of `slider` because a newer one is written right away.
    pub fn cancel(&mut self, slider: Slider) {
        self.waiting.retain(|(queued, _)| *queued != slider);
        if self.waiting.is_empty() {
            self.deadline = None;
        }
    }

    /// When the waiting values are due, if there are any.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Takes the waiting values to write them now.
    pub fn take(&mut self) -> Vec<(Slider, f32)> {
        self.deadline = None;
        std::mem::take(&mut self.waiting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_latest_value_and_the_first_deadline() {
        let mut throttle = SliderThrottle::default();
        assert_eq!(throttle.deadline(), None);

        let start = Instant::now();
        let later = start + Duration::from_millis(15);
        throttle.queue(Slider::OutputVolume, 0.3, start);
        throttle.queue(Slider::OutputVolume, 0.7, later);
        throttle.queue(Slider::DisplayBrightness, 0.5, later);
        assert_eq!(throttle.deadline(), Some(start + WRITE_INTERVAL));

        let expected = [
            (Slider::OutputVolume, 0.7),
            (Slider::DisplayBrightness, 0.5),
        ];
        assert_eq!(throttle.take(), expected);
        assert_eq!(throttle.deadline(), None);
        assert_eq!(throttle.take(), []);
    }

    #[test]
    fn canceling_the_last_value_clears_the_deadline() {
        let mut throttle = SliderThrottle::default();
        let now = Instant::now();
        throttle.queue(Slider::InputVolume, 0.4, now);
        throttle.queue(Slider::OutputVolume, 0.4, now);

        throttle.cancel(Slider::InputVolume);
        assert!(throttle.deadline().is_some());
        throttle.cancel(Slider::OutputVolume);
        assert_eq!(throttle.deadline(), None);
    }
}
