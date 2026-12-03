use crate::keys::TerminalEnvironment;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WheelScrollLines {
    Fixed(f64),
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelDirection {
    Backward,
    Forward,
}

const BURST_GAP_MS: f64 = 5.0;
const GESTURE_GAP_MS: f64 = 200.0;
const REFERENCE_GAP_MS: f64 = 100.0;
const MAX_AUTO_LINES: f64 = 6.0;

pub fn terminal_accelerates_wheel(env: TerminalEnvironment<'_>) -> bool {
    cfg!(target_os = "macos")
        && env.ssh_connection.is_none()
        && env.ssh_client.is_none()
        && env.ssh_tty.is_none()
}

#[derive(Clone, Debug)]
pub struct WheelScrollAccelerator {
    lines: WheelScrollLines,
    accelerate: bool,
    last_time: f64,
    last_direction: Option<WheelDirection>,
    average_gap: Option<f64>,
    carry: f64,
}

impl WheelScrollAccelerator {
    pub fn new(lines: WheelScrollLines, accelerate: bool) -> Self {
        Self {
            lines,
            accelerate,
            last_time: f64::NEG_INFINITY,
            last_direction: None,
            average_gap: None,
            carry: 0.0,
        }
    }

    pub fn for_terminal(lines: WheelScrollLines, env: TerminalEnvironment<'_>) -> Self {
        Self::new(lines, !terminal_accelerates_wheel(env))
    }

    pub fn set_lines(&mut self, lines: WheelScrollLines) {
        self.lines = lines;
        self.reset();
    }

    pub fn next(&mut self, direction: WheelDirection, now: f64) -> usize {
        if let WheelScrollLines::Fixed(lines) = self.lines {
            return if lines.is_finite() {
                lines.floor().max(1.0) as usize
            } else {
                1
            };
        }
        if !self.accelerate {
            return 1;
        }

        let gap = now - self.last_time;
        let same_gesture = Some(direction) == self.last_direction && gap <= GESTURE_GAP_MS;
        self.last_time = now;
        self.last_direction = Some(direction);
        if !same_gesture {
            self.average_gap = None;
            self.carry = 0.0;
            return 1;
        }
        if gap < BURST_GAP_MS {
            return 1;
        }

        let average = match self.average_gap {
            None => gap,
            Some(average) => (average + gap) / 2.0,
        };
        self.average_gap = Some(average);
        let lines = (REFERENCE_GAP_MS / average).clamp(1.0, MAX_AUTO_LINES) + self.carry;
        let whole = lines.floor();
        self.carry = lines - whole;
        whole as usize
    }

    fn reset(&mut self) {
        self.last_time = f64::NEG_INFINITY;
        self.last_direction = None;
        self.average_gap = None;
        self.carry = 0.0;
    }
}
