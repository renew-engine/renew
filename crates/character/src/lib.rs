//! Kinematic character movement over the rigid-body world: sweeps, sliding, steps, slopes, ground snapping and moving platforms.

#![deny(clippy::print_stdout, clippy::print_stderr)]
#![deny(clippy::float_arithmetic)]

use renew_fixed as _;
use renew_rigid as _;
