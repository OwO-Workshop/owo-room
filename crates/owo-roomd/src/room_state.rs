//! Pure 4-state `OwO Mux` sidebar status derivation for live `owo-roomd` sessions.
//!
//! Priority invariant: `error > needs_attention > running > stopped`.

use owo_room_core::REQUIRE_VISIBLE_REC_INDICATOR;

/// Day-1 sidebar subtitle shown in `OwO Mux` whenever `OwO Speak` recording is active.
pub const REC_SUBTITLE: &str = "● REC · OwO Speak";

/// 4-state `OwO Mux` sidebar session status wire values (`owo-mux-core` `SessionStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MuxSessionStatus {
    /// Highest active priority: ICE connection drop or active `drive` terminal share alert.
    Error,
    /// Second active priority: guest knocking in lobby or active `watch` terminal share.
    NeedsAttention,
    /// Normal active call with no higher-priority condition.
    Running,
    /// Room ended or inactive.
    Stopped,
}

impl MuxSessionStatus {
    /// Returns the lowercase wire identifier expected by `OwO Mux` `set_session_status`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::NeedsAttention => "needs_attention",
            Self::Running => "running",
            Self::Stopped => "stopped",
        }
    }
}

/// Generic `OwO Mux` session indicator wire values (`owo-mux-core` `SessionIndicator`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MuxSessionIndicator {
    /// No active recording indicator.
    None,
    /// Active `OwO Speak` recording indicator.
    Recording,
}

impl MuxSessionIndicator {
    /// Returns the lowercase wire identifier expected by `OwO Mux` `set_session_status`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Recording => "recording",
        }
    }
}

/// Pure snapshot of live room signals used to derive `OwO Mux` sidebar status and REC metadata.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoomMuxSignals {
    /// `true` while a room session is active; `false` when ended / inactive.
    pub room_active: bool,
    /// `true` when an ICE connection drop is active.
    pub ice_dropped: bool,
    /// `true` when a `drive` (interactive remote input) terminal share alert is active.
    pub drive_share_alert: bool,
    /// `true` when one or more guests are knocking in the lobby.
    pub guest_knocking: bool,
    /// `true` when one or more `watch` (read-only) terminal shares are active.
    pub watch_share_active: bool,
    /// `true` when `OwO Speak` recording is active (`[ROOM-10]`).
    pub recording_active: bool,
}

/// Derived `OwO Mux` `set_session_status` payload fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxStatusUpdate {
    /// Derived 4-state sidebar status.
    pub status: MuxSessionStatus,
    /// Sidebar subtitle (`REC_SUBTITLE` when recording, `""` to clear when not recording).
    pub subtitle: &'static str,
    /// Capability-gated generic indicator (`"recording"` or `"none"`).
    pub indicator: MuxSessionIndicator,
}

/// Derives the 4-state `OwO Mux` sidebar status with strict priority:
/// `error > needs_attention > running > stopped`.
///
/// - When `room_active` is `false`, returns [`MuxSessionStatus::Stopped`].
/// - Otherwise:
///   - `ice_dropped || drive_share_alert` -> [`MuxSessionStatus::Error`]
///   - `guest_knocking || watch_share_active` -> [`MuxSessionStatus::NeedsAttention`]
///   - otherwise -> [`MuxSessionStatus::Running`]
#[must_use]
pub const fn derive_mux_status(signals: &RoomMuxSignals) -> MuxSessionStatus {
    if !signals.room_active {
        return MuxSessionStatus::Stopped;
    }
    if signals.ice_dropped || signals.drive_share_alert {
        return MuxSessionStatus::Error;
    }
    if signals.guest_knocking || signals.watch_share_active {
        return MuxSessionStatus::NeedsAttention;
    }
    MuxSessionStatus::Running
}

/// Derives the full `set_session_status` update (status + REC subtitle + generic indicator).
#[must_use]
pub const fn derive_mux_update(signals: &RoomMuxSignals) -> MuxStatusUpdate {
    const { assert!(REQUIRE_VISIBLE_REC_INDICATOR) };
    let status = derive_mux_status(signals);
    let (subtitle, indicator) = if signals.recording_active {
        (REC_SUBTITLE, MuxSessionIndicator::Recording)
    } else {
        ("", MuxSessionIndicator::None)
    };
    MuxStatusUpdate {
        status,
        subtitle,
        indicator,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_mux_status_exhaustive_priority_matrix() {
        for room_active in [false, true] {
            for ice_dropped in [false, true] {
                for drive_share_alert in [false, true] {
                    for guest_knocking in [false, true] {
                        for watch_share_active in [false, true] {
                            for recording_active in [false, true] {
                                let signals = RoomMuxSignals {
                                    room_active,
                                    ice_dropped,
                                    drive_share_alert,
                                    guest_knocking,
                                    watch_share_active,
                                    recording_active,
                                };
                                let got = derive_mux_status(&signals);
                                let expected = if !room_active {
                                    MuxSessionStatus::Stopped
                                } else if ice_dropped || drive_share_alert {
                                    MuxSessionStatus::Error
                                } else if guest_knocking || watch_share_active {
                                    MuxSessionStatus::NeedsAttention
                                } else {
                                    MuxSessionStatus::Running
                                };
                                assert_eq!(
                                    got, expected,
                                    "priority mismatch for signals={signals:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn derive_mux_status_wire_names_and_explicit_cases() {
        let ended = RoomMuxSignals::default();
        assert_eq!(derive_mux_status(&ended), MuxSessionStatus::Stopped);
        assert_eq!(derive_mux_status(&ended).as_str(), "stopped");

        let running = RoomMuxSignals {
            room_active: true,
            ..RoomMuxSignals::default()
        };
        assert_eq!(derive_mux_status(&running), MuxSessionStatus::Running);
        assert_eq!(derive_mux_status(&running).as_str(), "running");

        let knocking = RoomMuxSignals {
            room_active: true,
            guest_knocking: true,
            ..RoomMuxSignals::default()
        };
        assert_eq!(
            derive_mux_status(&knocking),
            MuxSessionStatus::NeedsAttention
        );
        assert_eq!(derive_mux_status(&knocking).as_str(), "needs_attention");

        let watch_share = RoomMuxSignals {
            room_active: true,
            watch_share_active: true,
            ..RoomMuxSignals::default()
        };
        assert_eq!(
            derive_mux_status(&watch_share),
            MuxSessionStatus::NeedsAttention
        );

        let ice_over_knock = RoomMuxSignals {
            room_active: true,
            ice_dropped: true,
            guest_knocking: true,
            watch_share_active: true,
            ..RoomMuxSignals::default()
        };
        assert_eq!(derive_mux_status(&ice_over_knock), MuxSessionStatus::Error);
        assert_eq!(derive_mux_status(&ice_over_knock).as_str(), "error");

        let drive_over_watch = RoomMuxSignals {
            room_active: true,
            drive_share_alert: true,
            watch_share_active: true,
            ..RoomMuxSignals::default()
        };
        assert_eq!(
            derive_mux_status(&drive_over_watch),
            MuxSessionStatus::Error
        );
    }

    #[test]
    fn derive_mux_update_sets_and_clears_rec_subtitle_and_indicator() {
        let rec_on = RoomMuxSignals {
            room_active: true,
            recording_active: true,
            ..RoomMuxSignals::default()
        };
        let update_on = derive_mux_update(&rec_on);
        assert_eq!(update_on.status, MuxSessionStatus::Running);
        assert_eq!(update_on.subtitle, REC_SUBTITLE);
        assert_eq!(update_on.indicator, MuxSessionIndicator::Recording);
        assert_eq!(update_on.indicator.as_str(), "recording");

        let rec_off = RoomMuxSignals {
            room_active: true,
            recording_active: false,
            ..RoomMuxSignals::default()
        };
        let update_off = derive_mux_update(&rec_off);
        assert_eq!(update_off.status, MuxSessionStatus::Running);
        assert_eq!(update_off.subtitle, "");
        assert_eq!(update_off.indicator, MuxSessionIndicator::None);
        assert_eq!(update_off.indicator.as_str(), "none");
    }
}
