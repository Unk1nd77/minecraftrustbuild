use azalea_buf::AzBuf;
use azalea_core::{direction::Direction, position::BlockPos};
use azalea_protocol_macros::ServerboundGamePacket;

#[derive(AzBuf, Clone, Debug, PartialEq, ServerboundGamePacket)]
pub struct ServerboundPlayerAction {
    pub action: Action,
    pub pos: BlockPos,
    pub direction: Direction,
    #[var]
    pub seq: u32,
}

#[derive(AzBuf, Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    // MC 26.3 put a new action at 1 and moved the rest up by one (the Horizon
    // 26.3 server and its own client: START 0, ABORT 2, STOP 3, SWAP 7).
    StartDestroyBlock = 0,
    /// New in 26.3; the server ignores it (Horizon `packets.rs`: `1 => {}`).
    Reserved1 = 1,
    AbortDestroyBlock = 2,
    StopDestroyBlock = 3,
    DropAllItems = 4,
    DropItem = 5,
    ReleaseUseItem = 6,
    SwapItemWithOffhand = 7,
}
