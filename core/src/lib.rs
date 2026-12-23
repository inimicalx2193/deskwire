//! Platform-independent parts of Deskwire, shared by the host and clients.

pub mod canvas;
pub mod files;
pub mod h264;
pub mod input_map;
pub mod planner;
pub mod secure;
pub mod segments;
pub mod wire;

pub const PORT: u16 = 47800;
