/*!
 * The host boundary.
 *
 * Time, console output, and other non-architectural services live behind this
 * trait.  The CPU core itself contains no I/O, no clock reads, and no
 * allocation; B17–B19 will extend this seam as timers and devices are ported.
 */

/// Minimal host services required by the core.
pub trait Host {
    /// Monotonic guest time in nanoseconds.  Deterministic hosts can derive
    /// this from an instruction count, matching the JS `System.now_ns()` seam.
    fn now_ns(&self) -> u64 {
        0
    }

    /// Called once per retired instruction.  Debug/trace hosts can override
    /// it; the default is a no-op.
    fn instruction_retired(&mut self, _pc: u32) {}
}

/// A host with no time source and no trace sink.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullHost;

impl Host for NullHost {}
