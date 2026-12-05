//! Bounded parser and frame sampler for Qfusion player `animation.cfg` files.

use std::fmt;
use std::str;

const MAX_ANIMATION_CONFIG_BYTES: usize = 1024 * 1024;
const MAX_ANIMATION_TOKENS: usize = 4096;
const MAX_ANIMATION_DIRECTIVES: usize = 4096;
const TOTAL_PLAYER_ANIMATIONS: usize = 50;
const NUMBERED_PLAYER_ANIMATIONS: usize = 49;

/// Qfusion player-animation identifiers.
///
/// Animation ID zero is reserved for "no animation". The remaining numeric
/// values preserve the legacy `ANIM_*` values from `gs_public.h`.
#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayerAnimation {
    None = 0,
    BothDeath1 = 1,
    BothDead1 = 2,
    BothDeath2 = 3,
    BothDead2 = 4,
    BothDeath3 = 5,
    BothDead3 = 6,
    LegsStandIdle = 7,
    LegsWalkForward = 8,
    LegsWalkBack = 9,
    LegsWalkLeft = 10,
    LegsWalkRight = 11,
    LegsRunForward = 12,
    LegsRunBack = 13,
    LegsRunLeft = 14,
    LegsRunRight = 15,
    LegsJumpLeg1 = 16,
    LegsJumpLeg2 = 17,
    LegsJumpNeutral = 18,
    LegsLand = 19,
    LegsCrouchIdle = 20,
    LegsCrouchWalk = 21,
    LegsSwimForward = 22,
    LegsSwimNeutral = 23,
    LegsWalljump = 24,
    LegsWalljumpLeft = 25,
    LegsWalljumpRight = 26,
    LegsWalljumpBack = 27,
    LegsDash = 28,
    LegsDashLeft = 29,
    LegsDashRight = 30,
    LegsDashBack = 31,
    TorsoHoldBlade = 32,
    TorsoHoldPistol = 33,
    TorsoHoldLightweapon = 34,
    TorsoHoldHeavyweapon = 35,
    TorsoHoldAimweapon = 36,
    TorsoShootBlade = 37,
    TorsoShootPistol = 38,
    TorsoShootLightweapon = 39,
    TorsoShootHeavyweapon = 40,
    TorsoShootAimweapon = 41,
    TorsoWeaponSwitchout = 42,
    TorsoWeaponSwitchin = 43,
    TorsoDrophold = 44,
    TorsoDrop = 45,
    TorsoSwim = 46,
    TorsoPain1 = 47,
    TorsoPain2 = 48,
    TorsoPain3 = 49,
}

impl Default for PlayerAnimation {
    fn default() -> Self {
        Self::None
    }
}

impl PlayerAnimation {
    /// Returns the legacy numeric animation ID.
    pub const fn id(self) -> usize {
        self as usize
    }
}

impl TryFrom<usize> for PlayerAnimation {
    type Error = ();

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        Ok(match value {
            0 => Self::None,
            1 => Self::BothDeath1,
            2 => Self::BothDead1,
            3 => Self::BothDeath2,
            4 => Self::BothDead2,
            5 => Self::BothDeath3,
            6 => Self::BothDead3,
            7 => Self::LegsStandIdle,
            8 => Self::LegsWalkForward,
            9 => Self::LegsWalkBack,
            10 => Self::LegsWalkLeft,
            11 => Self::LegsWalkRight,
            12 => Self::LegsRunForward,
            13 => Self::LegsRunBack,
            14 => Self::LegsRunLeft,
            15 => Self::LegsRunRight,
            16 => Self::LegsJumpLeg1,
            17 => Self::LegsJumpLeg2,
            18 => Self::LegsJumpNeutral,
            19 => Self::LegsLand,
            20 => Self::LegsCrouchIdle,
            21 => Self::LegsCrouchWalk,
            22 => Self::LegsSwimForward,
            23 => Self::LegsSwimNeutral,
            24 => Self::LegsWalljump,
            25 => Self::LegsWalljumpLeft,
            26 => Self::LegsWalljumpRight,
            27 => Self::LegsWalljumpBack,
            28 => Self::LegsDash,
            29 => Self::LegsDashLeft,
            30 => Self::LegsDashRight,
            31 => Self::LegsDashBack,
            32 => Self::TorsoHoldBlade,
            33 => Self::TorsoHoldPistol,
            34 => Self::TorsoHoldLightweapon,
            35 => Self::TorsoHoldHeavyweapon,
            36 => Self::TorsoHoldAimweapon,
            37 => Self::TorsoShootBlade,
            38 => Self::TorsoShootPistol,
            39 => Self::TorsoShootLightweapon,
            40 => Self::TorsoShootHeavyweapon,
            41 => Self::TorsoShootAimweapon,
            42 => Self::TorsoWeaponSwitchout,
            43 => Self::TorsoWeaponSwitchin,
            44 => Self::TorsoDrophold,
            45 => Self::TorsoDrop,
            46 => Self::TorsoSwim,
            47 => Self::TorsoPain1,
            48 => Self::TorsoPain2,
            49 => Self::TorsoPain3,
            _ => return Err(()),
        })
    }
}

/// Voice/gender selector parsed from the `sex` directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayerSex {
    #[default]
    Male,
    Female,
    Neutral,
}

/// A four-field numbered player-animation record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerAnimationClip {
    /// Inclusive first IQM frame.
    pub first_frame: usize,
    /// Inclusive last IQM frame.
    pub last_frame: usize,
    /// Number of frames in the looping tail.
    pub looping_frames: usize,
    /// Effective frames per second (always at least 10).
    pub fps: usize,
    /// Milliseconds per frame: `1000 / fps`.
    pub frametime: f32,
}

impl Default for PlayerAnimationClip {
    fn default() -> Self {
        Self {
            first_frame: 0,
            last_frame: 0,
            looping_frames: 1,
            fps: 15,
            frametime: 1000.0 / 15.0,
        }
    }
}

/// One `tagmask` attachment and its transform.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerAnimationTagMask {
    /// Bone that owns the mask.
    pub bone_name: String,
    /// Attachment/tag name.
    pub tag_name: String,
    /// Forward, right, and up offset.
    pub offset: [f32; 3],
    /// Pitch, yaw, and roll rotation.
    pub rotation: [f32; 3],
}

impl PlayerAnimationTagMask {
    pub fn bone(&self) -> &str {
        &self.bone_name
    }

    pub fn tag(&self) -> &str {
        &self.tag_name
    }

    pub fn forward(&self) -> f32 {
        self.offset[0]
    }

    pub fn right(&self) -> f32 {
        self.offset[1]
    }

    pub fn up(&self) -> f32 {
        self.offset[2]
    }

    pub fn pitch(&self) -> f32 {
        self.rotation[0]
    }

    pub fn yaw(&self) -> f32 {
        self.rotation[1]
    }

    pub fn roll(&self) -> f32 {
        self.rotation[2]
    }
}

/// Structured player-animation configuration parse failure.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerAnimationError {
    TooLarge,
    InvalidUtf8,
    InvalidFrameCount,
    UnterminatedQuote {
        line: usize,
        column: usize,
    },
    UnterminatedComment {
        line: usize,
        column: usize,
    },
    TooManyTokens {
        limit: usize,
    },
    TooManyDirectives {
        limit: usize,
    },
    MissingValue {
        directive: &'static str,
        field: &'static str,
        line: usize,
    },
    InvalidInteger {
        context: &'static str,
        field: &'static str,
        line: usize,
        value: String,
    },
    InvalidFloat {
        directive: &'static str,
        field: &'static str,
        line: usize,
        value: String,
    },
    InvalidSex {
        line: usize,
        value: String,
    },
    UnknownDirective {
        line: usize,
        directive: String,
    },
    UnknownPart {
        directive: &'static str,
        line: usize,
        part: String,
    },
    MissingAnimations {
        found: usize,
        required: usize,
    },
    TooManyAnimationRecords {
        limit: usize,
    },
    InvalidFrameRange {
        animation: PlayerAnimation,
        first_frame: usize,
        last_frame: usize,
    },
    InvalidLoopingFrames {
        animation: PlayerAnimation,
        looping_frames: i64,
    },
}

impl fmt::Display for PlayerAnimationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "player animation config exceeds 1 MiB"),
            Self::InvalidUtf8 => write!(f, "player animation config is not UTF-8"),
            Self::InvalidFrameCount => {
                write!(f, "player animation config requires at least one IQM frame")
            }
            Self::UnterminatedQuote { line, column } => {
                write!(
                    f,
                    "unterminated quoted value at line {line}, column {column}"
                )
            }
            Self::UnterminatedComment { line, column } => {
                write!(
                    f,
                    "unterminated block comment at line {line}, column {column}"
                )
            }
            Self::TooManyTokens { limit } => {
                write!(f, "player animation config exceeds {limit} tokens")
            }
            Self::TooManyDirectives { limit } => {
                write!(f, "player animation config exceeds {limit} directives")
            }
            Self::MissingValue {
                directive,
                field,
                line,
            } => write!(f, "missing {field} for {directive} at line {line}"),
            Self::InvalidInteger {
                context,
                field,
                line,
                value,
            } => write!(
                f,
                "invalid integer '{value}' for {context} {field} at line {line}"
            ),
            Self::InvalidFloat {
                directive,
                field,
                line,
                value,
            } => write!(
                f,
                "invalid floating-point value '{value}' for {directive} {field} at line {line}"
            ),
            Self::InvalidSex { line, value } => {
                write!(f, "invalid sex '{value}' at line {line}")
            }
            Self::UnknownDirective { line, directive } => {
                write!(
                    f,
                    "unknown animation directive '{directive}' at line {line}"
                )
            }
            Self::UnknownPart {
                directive,
                line,
                part,
            } => write!(f, "unknown {directive} player part '{part}' at line {line}"),
            Self::MissingAnimations { found, required } => write!(
                f,
                "missing numbered player animation records: found {found}, require {required}"
            ),
            Self::TooManyAnimationRecords { limit } => {
                write!(
                    f,
                    "player animation config exceeds {limit} numbered records"
                )
            }
            Self::InvalidFrameRange {
                animation,
                first_frame,
                last_frame,
            } => write!(
                f,
                "invalid frame range for {:?}: first {first_frame} exceeds inclusive last {last_frame}",
                animation
            ),
            Self::InvalidLoopingFrames {
                animation,
                looping_frames,
            } => write!(
                f,
                "invalid negative looping-frame count {looping_frames} for {:?}",
                animation
            ),
        }
    }
}

impl std::error::Error for PlayerAnimationError {}

/// Parsed Qfusion player-animation configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerAnimationConfig {
    pub sex: PlayerSex,
    pub pitch: f32,
    pub upper_root: Option<String>,
    pub head_root: Option<String>,
    pub upper_rotators: Vec<String>,
    pub head_rotators: Vec<String>,
    pub tag_masks: Vec<PlayerAnimationTagMask>,
    /// Indexed by legacy animation ID. Index zero is the reserved none clip.
    pub clips: [PlayerAnimationClip; TOTAL_PLAYER_ANIMATIONS],
}

impl PlayerAnimationConfig {
    /// Returns the immutable fixed-size clip table indexed by legacy animation ID.
    pub fn clips(&self) -> &[PlayerAnimationClip; TOTAL_PLAYER_ANIMATIONS] {
        &self.clips
    }

    /// Returns the immutable clip for one legacy Qfusion animation ID.
    pub fn clip(&self, animation: PlayerAnimation) -> &PlayerAnimationClip {
        &self.clips[animation.id()]
    }

    /// Parses a bounded Qfusion `animation.cfg` and clamps numbered frame ranges
    /// to `[0, frame_count - 1]`. Models without frames are rejected.
    pub fn parse(data: &[u8], frame_count: usize) -> Result<Self, PlayerAnimationError> {
        if data.len() > MAX_ANIMATION_CONFIG_BYTES {
            return Err(PlayerAnimationError::TooLarge);
        }
        if frame_count == 0 {
            return Err(PlayerAnimationError::InvalidFrameCount);
        }
        let text = str::from_utf8(data).map_err(|_| PlayerAnimationError::InvalidUtf8)?;
        let tokens = lex_animation_config(text)?;
        if tokens.len() > MAX_ANIMATION_TOKENS {
            return Err(PlayerAnimationError::TooManyTokens {
                limit: MAX_ANIMATION_TOKENS,
            });
        }

        let mut sex = PlayerSex::Male;
        let mut pitch = 1.0f32;
        let mut upper_root = None;
        let mut head_root = None;
        let mut upper_rotators = Vec::new();
        let mut head_rotators = Vec::new();
        let mut tag_masks = Vec::new();
        let mut clips = [PlayerAnimationClip::default(); TOTAL_PLAYER_ANIMATIONS];
        let mut record_count = 0usize;
        let mut record_field = [0i32; 4];
        let mut record_field_index = 0usize;
        let mut directive_count = 0usize;
        let mut pos = 0usize;
        let max_frame = frame_count.saturating_sub(1);
        let mut last_token_line = 1usize;

        while pos < tokens.len() {
            let token = &tokens[pos];
            last_token_line = token.line;
            if record_count < NUMBERED_PLAYER_ANIMATIONS && looks_like_integer(&token.text) {
                let field_names = ["first frame", "last frame", "looping frames", "FPS"];
                let value = token.text.parse::<i32>().map_err(|_| {
                    PlayerAnimationError::InvalidInteger {
                        context: "numbered animation record",
                        field: field_names[record_field_index],
                        line: token.line,
                        value: token.text.clone(),
                    }
                })?;
                record_field[record_field_index] = value;
                record_field_index += 1;
                pos += 1;

                if record_field_index == 4 {
                    let record = record_count + 1;
                    let first_field = record_field[0];
                    let last_field = record_field[1];
                    let looping_field = i64::from(record_field[2]);
                    let fps_field = record_field[3];

                    if looping_field < 0 {
                        let animation = PlayerAnimation::try_from(record)
                            .expect("record count is constrained to animation IDs 1..49");
                        return Err(PlayerAnimationError::InvalidLoopingFrames {
                            animation,
                            looping_frames: looping_field,
                        });
                    }

                    let first_frame = clamp_signed_frame(first_field, max_frame);
                    let last_frame = clamp_signed_frame(last_field, max_frame);
                    let animation = PlayerAnimation::try_from(record)
                        .expect("record count is constrained to animation IDs 1..49");
                    if first_field > last_field || first_frame > last_frame {
                        return Err(PlayerAnimationError::InvalidFrameRange {
                            animation,
                            first_frame,
                            last_frame,
                        });
                    }
                    let frame_distance =
                        i64::try_from(last_frame.saturating_sub(first_frame)).unwrap_or(i64::MAX);
                    if looping_field > frame_distance {
                        return Err(PlayerAnimationError::InvalidLoopingFrames {
                            animation,
                            looping_frames: looping_field,
                        });
                    }
                    let fps = usize::try_from(fps_field.max(10)).unwrap_or(10);
                    clips[record] = PlayerAnimationClip {
                        first_frame,
                        last_frame,
                        looping_frames: usize::try_from(looping_field).unwrap_or(0),
                        fps,
                        frametime: 1000.0 / fps as f32,
                    };

                    record_count += 1;
                    record_field_index = 0;
                    if record_count == NUMBERED_PLAYER_ANIMATIONS {
                        break;
                    }
                }
                continue;
            }

            if looks_like_integer(&token.text) {
                return Err(PlayerAnimationError::InvalidInteger {
                    context: "numbered animation record",
                    field: "field",
                    line: token.line,
                    value: token.text.clone(),
                });
            }

            directive_count += 1;
            if directive_count > MAX_ANIMATION_DIRECTIVES {
                return Err(PlayerAnimationError::TooManyDirectives {
                    limit: MAX_ANIMATION_DIRECTIVES,
                });
            }

            let directive = token.text.to_ascii_lowercase();
            pos += 1;
            match directive.as_str() {
                "pitch" => {
                    let value_token =
                        required_animation_token(&tokens, pos, "pitch", "value", token.line)?;
                    pos += 1;
                    let value = value_token.text.parse::<f32>().map_err(|_| {
                        PlayerAnimationError::InvalidFloat {
                            directive: "pitch",
                            field: "value",
                            line: value_token.line,
                            value: value_token.text.clone(),
                        }
                    })?;
                    if !value.is_finite() {
                        return Err(PlayerAnimationError::InvalidFloat {
                            directive: "pitch",
                            field: "value",
                            line: value_token.line,
                            value: value_token.text.clone(),
                        });
                    }
                    pitch = if value == 0.0 {
                        1.0
                    } else {
                        value.clamp(0.8, 1.2)
                    };
                }
                "sex" => {
                    let value_token =
                        required_animation_token(&tokens, pos, "sex", "value", token.line)?;
                    pos += 1;
                    let mut chars = value_token.text.chars();
                    let first = chars.next();
                    sex = match first {
                        Some('m') | Some('M') => PlayerSex::Male,
                        Some('f') | Some('F') => PlayerSex::Female,
                        Some('n') | Some('N') => PlayerSex::Neutral,
                        _ => {
                            return Err(PlayerAnimationError::InvalidSex {
                                line: value_token.line,
                                value: value_token.text.clone(),
                            });
                        }
                    };
                }
                "rotationbone" => {
                    let part_token =
                        required_animation_token(&tokens, pos, "rotationbone", "part", token.line)?;
                    pos += 1;
                    let name_token = required_animation_token(
                        &tokens,
                        pos,
                        "rotationbone",
                        "bone name",
                        token.line,
                    )?;
                    pos += 1;
                    if name_token.text.is_empty() {
                        return Err(PlayerAnimationError::MissingValue {
                            directive: "rotationbone",
                            field: "bone name",
                            line: name_token.line,
                        });
                    }
                    if part_token.text.eq_ignore_ascii_case("upper") {
                        upper_rotators.push(name_token.text.clone());
                    } else if part_token.text.eq_ignore_ascii_case("head") {
                        head_rotators.push(name_token.text.clone());
                    } else {
                        return Err(PlayerAnimationError::UnknownPart {
                            directive: "rotationbone",
                            line: part_token.line,
                            part: part_token.text.clone(),
                        });
                    }
                }
                "rootanim" => {
                    let part_token =
                        required_animation_token(&tokens, pos, "rootanim", "part", token.line)?;
                    pos += 1;
                    let name_token = required_animation_token(
                        &tokens,
                        pos,
                        "rootanim",
                        "bone name",
                        token.line,
                    )?;
                    pos += 1;
                    if name_token.text.is_empty() {
                        return Err(PlayerAnimationError::MissingValue {
                            directive: "rootanim",
                            field: "bone name",
                            line: name_token.line,
                        });
                    }
                    if part_token.text.eq_ignore_ascii_case("upper") {
                        upper_root = Some(name_token.text.clone());
                    } else if part_token.text.eq_ignore_ascii_case("head") {
                        head_root = Some(name_token.text.clone());
                    } else if part_token.text.eq_ignore_ascii_case("lower") {
                        // Lower is always the skeleton root in Qfusion.
                    } else {
                        return Err(PlayerAnimationError::UnknownPart {
                            directive: "rootanim",
                            line: part_token.line,
                            part: part_token.text.clone(),
                        });
                    }
                }
                "tagmask" => {
                    let bone_token =
                        required_animation_token(&tokens, pos, "tagmask", "bone name", token.line)?;
                    pos += 1;
                    let tag_token =
                        required_animation_token(&tokens, pos, "tagmask", "tag name", token.line)?;
                    pos += 1;
                    if bone_token.text.is_empty() {
                        return Err(PlayerAnimationError::MissingValue {
                            directive: "tagmask",
                            field: "bone name",
                            line: bone_token.line,
                        });
                    }
                    if tag_token.text.is_empty() {
                        return Err(PlayerAnimationError::MissingValue {
                            directive: "tagmask",
                            field: "tag name",
                            line: tag_token.line,
                        });
                    }
                    let mut floats = [0.0f32; 6];
                    let field_names = ["forward", "right", "up", "pitch", "yaw", "roll"];
                    for (field_index, field) in field_names.iter().copied().enumerate() {
                        let value_token =
                            required_animation_token(&tokens, pos, "tagmask", field, token.line)?;
                        pos += 1;
                        let value = value_token.text.parse::<f32>().map_err(|_| {
                            PlayerAnimationError::InvalidFloat {
                                directive: "tagmask",
                                field,
                                line: value_token.line,
                                value: value_token.text.clone(),
                            }
                        })?;
                        if !value.is_finite() {
                            return Err(PlayerAnimationError::InvalidFloat {
                                directive: "tagmask",
                                field,
                                line: value_token.line,
                                value: value_token.text.clone(),
                            });
                        }
                        floats[field_index] = value;
                    }
                    tag_masks.push(PlayerAnimationTagMask {
                        bone_name: bone_token.text.clone(),
                        tag_name: tag_token.text.clone(),
                        offset: [floats[0], floats[1], floats[2]],
                        rotation: [floats[3], floats[4], floats[5]],
                    });
                }
                _ => {
                    return Err(PlayerAnimationError::UnknownDirective {
                        line: token.line,
                        directive: token.text.clone(),
                    });
                }
            }
        }

        if record_count < NUMBERED_PLAYER_ANIMATIONS {
            if record_field_index != 0 {
                let missing_field =
                    ["first frame", "last frame", "looping frames", "FPS"][record_field_index];
                return Err(PlayerAnimationError::MissingValue {
                    directive: "numbered animation record",
                    field: missing_field,
                    line: last_token_line,
                });
            }
            return Err(PlayerAnimationError::MissingAnimations {
                found: record_count,
                required: NUMBERED_PLAYER_ANIMATIONS,
            });
        }

        Ok(Self {
            sex,
            pitch,
            upper_root,
            head_root,
            upper_rotators,
            head_rotators,
            tag_masks,
            clips,
        })
    }
}

/// Which of the three player parts receives an animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayerPart {
    Lower,
    Upper,
    Head,
}

impl PlayerPart {
    const fn index(self) -> usize {
        match self {
            Self::Lower => 0,
            Self::Upper => 1,
            Self::Head => 2,
        }
    }
}

/// The continuous base channel or overriding event channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimationChannel {
    Base,
    Event,
}

impl AnimationChannel {
    const fn index(self) -> usize {
        match self {
            Self::Base => 0,
            Self::Event => 1,
        }
    }
}

/// One player's sampled frame and previous interpolated frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameSample {
    pub old_frame: usize,
    pub frame: usize,
    pub fraction: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ChannelState {
    animation: Option<PlayerAnimation>,
    frame: usize,
    start_millis: u64,
    lerp_fraction: f32,
}

impl Default for ChannelState {
    fn default() -> Self {
        Self {
            animation: None,
            frame: 0,
            start_millis: 0,
            lerp_fraction: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PendingAnimation {
    animation: PlayerAnimation,
    start_millis: Option<u64>,
}

/// Runtime player-animation mixer with separate base and event channels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerAnimationState {
    channels: [[ChannelState; 2]; 3],
    pending: [[Option<PendingAnimation>; 2]; 3],
    last_frames: [usize; 3],
    old_frames: [usize; 3],
}

impl Default for PlayerAnimationState {
    fn default() -> Self {
        Self {
            channels: [[ChannelState::default(); 2]; 3],
            pending: [[None; 2]; 3],
            last_frames: [0; 3],
            old_frames: [0; 3],
        }
    }
}

impl PlayerAnimationState {
    /// Buffers an animation for the next sample at that sample's current time.
    pub fn set_animation(
        &mut self,
        part: PlayerPart,
        channel: AnimationChannel,
        animation: PlayerAnimation,
    ) {
        if animation == PlayerAnimation::None {
            return;
        }
        let pending = &mut self.pending[part.index()][channel.index()];
        if channel == AnimationChannel::Event
            && matches!(
                pending.as_ref(),
                Some(pending)
                    if pending.animation == PlayerAnimation::BothDeath1
                        || pending.animation == PlayerAnimation::BothDead1
            )
        {
            return;
        }
        *pending = Some(PendingAnimation {
            animation,
            start_millis: None,
        });
    }

    /// Buffers an animation to begin at an explicit presentation timestamp.
    pub fn set_animation_at(
        &mut self,
        part: PlayerPart,
        channel: AnimationChannel,
        animation: PlayerAnimation,
        start_millis: u64,
    ) {
        if animation == PlayerAnimation::None {
            return;
        }
        let pending = &mut self.pending[part.index()][channel.index()];
        if channel == AnimationChannel::Event
            && matches!(
                pending.as_ref(),
                Some(pending)
                    if pending.animation == PlayerAnimation::BothDeath1
                        || pending.animation == PlayerAnimation::BothDead1
            )
        {
            return;
        }
        *pending = Some(PendingAnimation {
            animation,
            start_millis: Some(start_millis),
        });
    }

    /// Samples all three player parts at `time_millis`.
    pub fn sample(&mut self, time_millis: u64, config: &PlayerAnimationConfig) -> [FrameSample; 3] {
        for part_index in 0..3 {
            for channel_index in 0..2 {
                let pending = self.pending[part_index][channel_index].take();
                if let Some(pending) = pending {
                    let channel = &mut self.channels[part_index][channel_index];
                    if channel_index == AnimationChannel::Base.index() {
                        if channel.animation != Some(pending.animation) {
                            channel.animation = Some(pending.animation);
                            channel.start_millis = pending.start_millis.unwrap_or(time_millis);
                            channel.frame = 0;
                            channel.lerp_fraction = 0.0;
                        }
                    } else {
                        channel.animation = Some(pending.animation);
                        channel.start_millis = pending.start_millis.unwrap_or(time_millis);
                        channel.frame = 0;
                        channel.lerp_fraction = 0.0;
                    }
                }
            }
        }

        for part_index in 0..3 {
            for channel_index in 0..2 {
                let channel = &mut self.channels[part_index][channel_index];
                if let Some(animation) = channel.animation {
                    let animation_id = animation.id();
                    let clip = &config.clips[animation_id];
                    let (frame, fraction) = gs_frame_for_time(
                        time_millis,
                        channel.start_millis,
                        clip.frametime,
                        clip.first_frame,
                        clip.last_frame,
                        clip.looping_frames,
                        channel_index == AnimationChannel::Base.index(),
                    );
                    if frame == usize::MAX {
                        debug_assert!(channel_index == AnimationChannel::Event.index());
                        channel.animation = None;
                        channel.frame = 0;
                        channel.lerp_fraction = 0.0;
                    } else {
                        channel.frame = frame;
                        channel.lerp_fraction = fraction;
                    }
                }
            }
        }

        let mut result = [
            FrameSample::default(),
            FrameSample::default(),
            FrameSample::default(),
        ];
        for part_index in 0..3 {
            let event = &self.channels[part_index][AnimationChannel::Event.index()];
            let base = &self.channels[part_index][AnimationChannel::Base.index()];
            let selected = if event.animation.is_some() {
                (event.frame, event.lerp_fraction)
            } else {
                (base.frame, base.lerp_fraction)
            };

            let last_frame = self.last_frames[part_index];
            let old_frame = if last_frame == 0 || self.old_frames[part_index] == 0 {
                selected.0
            } else if selected.0 != last_frame {
                last_frame
            } else {
                self.old_frames[part_index]
            };

            result[part_index] = FrameSample {
                old_frame,
                frame: selected.0,
                fraction: selected.1,
            };
            self.last_frames[part_index] = selected.0;
            self.old_frames[part_index] = old_frame;
        }
        result
    }

    /// Cancels both pending and active event-channel animations for every part.
    pub fn clear_events(&mut self) {
        for part_index in 0..3 {
            self.pending[part_index][AnimationChannel::Event.index()] = None;
            self.channels[part_index][AnimationChannel::Event.index()] = ChannelState::default();
        }
    }
}

fn gs_frame_for_time(
    cur_time: u64,
    start_time: u64,
    frametime: f32,
    first_frame: usize,
    last_frame: usize,
    looping_frames: usize,
    force_loop: bool,
) -> (usize, f32) {
    if cur_time <= start_time {
        return (first_frame, 0.0);
    }
    if first_frame == last_frame {
        return (first_frame, 1.0);
    }

    let running_time = cur_time - start_time;
    let mut frame_fraction = ((running_time as f64) / (frametime as f64)) as f32;
    let frame_count = frame_fraction as u32 as i128;
    frame_fraction -= frame_count as f32;
    let mut cur_frame = first_frame as i128 + frame_count;

    if cur_frame > last_frame as i128 {
        let mut effective_loop = looping_frames;
        if force_loop && effective_loop == 0 {
            effective_loop = last_frame.saturating_sub(first_frame);
        }

        if effective_loop != 0 {
            let distance = last_frame as i128 - first_frame as i128;
            let start_count = distance - effective_loop as i128;
            let num_loops = ((frame_count as i128 - start_count) / effective_loop as i128).max(0);
            cur_frame -= effective_loop as i128 * num_loops;
            if effective_loop == 1 {
                frame_fraction = 1.0;
            }
        } else {
            cur_frame = -1;
        }
    }

    if cur_frame < 0 {
        (usize::MAX, frame_fraction as f32)
    } else if cur_frame as u128 > usize::MAX as u128 {
        if force_loop {
            (first_frame, frame_fraction as f32)
        } else {
            (usize::MAX, frame_fraction as f32)
        }
    } else {
        (cur_frame as usize, frame_fraction as f32)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct AnimationToken {
    text: String,
    line: usize,
    column: usize,
}

fn lex_animation_config(text: &str) -> Result<Vec<AnimationToken>, PlayerAnimationError> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    let mut line = 1usize;
    let mut column = 1usize;

    while index < chars.len() {
        let c = chars[index];
        if c.is_whitespace() {
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
            index += 1;
            continue;
        }

        if c == '/' && chars.get(index + 1) == Some(&'/') {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
                column += 1;
            }
            continue;
        }

        if c == '/' && chars.get(index + 1) == Some(&'*') {
            let comment_line = line;
            let comment_column = column;
            index += 2;
            column += 2;
            let mut closed = false;
            while index < chars.len() {
                if chars[index] == '*' && chars.get(index + 1) == Some(&'/') {
                    index += 2;
                    column += 2;
                    closed = true;
                    break;
                }
                if chars[index] == '\n' {
                    line += 1;
                    column = 1;
                } else {
                    column += 1;
                }
                index += 1;
            }
            if !closed {
                return Err(PlayerAnimationError::UnterminatedComment {
                    line: comment_line,
                    column: comment_column,
                });
            }
            continue;
        }

        if c == '"' {
            let quote_line = line;
            let quote_column = column;
            index += 1;
            column += 1;
            let mut value = String::new();
            let mut closed = false;
            while index < chars.len() {
                let quoted = chars[index];
                if quoted == '"' {
                    index += 1;
                    column += 1;
                    closed = true;
                    break;
                }
                if quoted == '\n' {
                    return Err(PlayerAnimationError::UnterminatedQuote {
                        line: quote_line,
                        column: quote_column,
                    });
                }
                if quoted == '\\' && index + 1 < chars.len() {
                    index += 1;
                    column += 1;
                    value.push(chars[index]);
                } else {
                    value.push(quoted);
                }
                index += 1;
                column += 1;
            }
            if !closed {
                return Err(PlayerAnimationError::UnterminatedQuote {
                    line: quote_line,
                    column: quote_column,
                });
            }
            if tokens.len() >= MAX_ANIMATION_TOKENS {
                return Err(PlayerAnimationError::TooManyTokens {
                    limit: MAX_ANIMATION_TOKENS,
                });
            }
            tokens.push(AnimationToken {
                text: value,
                line: quote_line,
                column: quote_column,
            });
            continue;
        }

        let token_line = line;
        let token_column = column;
        let mut value = String::new();
        while index < chars.len() {
            let current = chars[index];
            if current.is_whitespace()
                || current == '"'
                || (current == '/' && chars.get(index + 1).is_some_and(|next| *next == '/'))
            {
                break;
            }
            value.push(current);
            index += 1;
            column += 1;
        }
        if value.is_empty() {
            continue;
        }
        if tokens.len() >= MAX_ANIMATION_TOKENS {
            return Err(PlayerAnimationError::TooManyTokens {
                limit: MAX_ANIMATION_TOKENS,
            });
        }
        tokens.push(AnimationToken {
            text: value,
            line: token_line,
            column: token_column,
        });
    }

    Ok(tokens)
}

fn required_animation_token<'a>(
    tokens: &'a [AnimationToken],
    pos: usize,
    directive: &'static str,
    field: &'static str,
    line: usize,
) -> Result<&'a AnimationToken, PlayerAnimationError> {
    tokens.get(pos).ok_or(PlayerAnimationError::MissingValue {
        directive,
        field,
        line,
    })
}

fn looks_like_integer(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit() || c == '+' || c == '-')
}

fn clamp_signed_frame(value: i32, max_frame: usize) -> usize {
    if value <= 0 {
        0
    } else {
        usize::try_from(value).unwrap_or(usize::MAX).min(max_frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn append_animation_records(text: &mut String, first_record: (i32, i32, i32, i32)) {
        use std::fmt::Write;

        for record in 1..=NUMBERED_PLAYER_ANIMATIONS {
            let values = if record == 1 {
                first_record
            } else {
                (0, 19, 0, 30)
            };
            writeln!(text, "{} {} {} {}", values.0, values.1, values.2, values.3).unwrap();
        }
    }

    fn parse_test_animation_config(first_record: (i32, i32, i32, i32)) -> PlayerAnimationConfig {
        let mut text = String::new();
        append_animation_records(&mut text, first_record);
        PlayerAnimationConfig::parse(text.as_bytes(), 20).unwrap()
    }

    #[test]
    fn animation_enum_preserves_qfusion_numeric_values() {
        assert_eq!(PlayerAnimation::None as usize, 0);
        assert_eq!(PlayerAnimation::BothDeath1 as usize, 1);
        assert_eq!(PlayerAnimation::BothDead1 as usize, 2);
        assert_eq!(PlayerAnimation::LegsRunBack as usize, 13);
        assert_eq!(PlayerAnimation::LegsJumpNeutral as usize, 18);
        assert_eq!(PlayerAnimation::LegsWalljumpRight as usize, 26);
        assert_eq!(PlayerAnimation::LegsDashLeft as usize, 29);
        assert_eq!(PlayerAnimation::TorsoHoldBlade as usize, 32);
        assert_eq!(PlayerAnimation::TorsoHoldLightweapon as usize, 34);
        assert_eq!(PlayerAnimation::TorsoHoldHeavyweapon as usize, 35);
        assert_eq!(PlayerAnimation::TorsoHoldAimweapon as usize, 36);
        assert_eq!(PlayerAnimation::TorsoShootLightweapon as usize, 39);
        assert_eq!(PlayerAnimation::TorsoShootHeavyweapon as usize, 40);
        assert_eq!(PlayerAnimation::TorsoShootAimweapon as usize, 41);
        assert_eq!(PlayerAnimation::TorsoWeaponSwitchin as usize, 43);
        assert_eq!(PlayerAnimation::TorsoWeaponSwitchout as usize, 42);
        assert_eq!(PlayerAnimation::TorsoPain1 as usize, 47);
        assert_eq!(PlayerAnimation::TorsoPain3 as usize, 49);

        for id in 0..=49 {
            assert_eq!(PlayerAnimation::try_from(id).unwrap().id(), id);
        }
        assert!(PlayerAnimation::try_from(50).is_err());
    }

    #[test]
    fn animation_config_parses_comments_quotes_roots_and_tagmask() {
        let mut text = String::from(
            "pitch 0.5 // clamp pitch to the Qfusion minimum\n\
             sex F\n\
             rootanim upper \"Upper Spine Root\"\n\
             rootanim head \"Head / Neck Bone\"\n\
             rootanim lower \"Ignored Lower Root\"\n\
             rotationbone upper \"Upper Rotator Bone\"\n\
             rotationbone head \"Head Rotator Bone\"\n\
             tagmask \"Upper Bone\" \"Weapon Tag\" 1.5 -2.25 3.75 -4.5 5.25 6.75\n",
        );
        append_animation_records(&mut text, (-5, 25, 3, 5));

        let config = PlayerAnimationConfig::parse(text.as_bytes(), 20).unwrap();
        assert_eq!(config.sex, PlayerSex::Female);
        assert_eq!(config.pitch, 0.8);
        assert_eq!(config.upper_root.as_deref(), Some("Upper Spine Root"));
        assert_eq!(config.head_root.as_deref(), Some("Head / Neck Bone"));
        assert_eq!(
            config.upper_rotators,
            vec!["Upper Rotator Bone".to_string()]
        );
        assert_eq!(config.head_rotators, vec!["Head Rotator Bone".to_string()]);
        assert_eq!(config.tag_masks.len(), 1);
        assert_eq!(config.tag_masks[0].bone_name, "Upper Bone");
        assert_eq!(config.tag_masks[0].tag_name, "Weapon Tag");
        assert_eq!(config.tag_masks[0].offset, [1.5, -2.25, 3.75]);
        assert_eq!(config.tag_masks[0].rotation, [-4.5, 5.25, 6.75]);
        assert_eq!(config.clips.len(), 50);

        let first = config.clips[PlayerAnimation::BothDeath1 as usize];
        assert_eq!(first.first_frame, 0);
        assert_eq!(first.last_frame, 19);
        assert_eq!(first.looping_frames, 3);
        assert_eq!(first.fps, 10);
        assert_eq!(first.frametime, 100.0);

        let none = config.clips[PlayerAnimation::None as usize];
        assert_eq!(none.first_frame, 0);
        assert_eq!(none.last_frame, 0);
        assert_eq!(none.fps, 15);
    }

    #[test]
    fn animation_config_rejects_missing_animation_records() {
        let err = PlayerAnimationError::MissingAnimations {
            found: 0,
            required: 49,
        };
        assert_eq!(
            PlayerAnimationConfig::parse(b"pitch 1.0\n", 20).unwrap_err(),
            err
        );
    }

    #[test]
    fn animation_config_rejects_zero_frame_count() {
        assert_eq!(
            PlayerAnimationConfig::parse(b"", 0).unwrap_err(),
            PlayerAnimationError::InvalidFrameCount
        );
    }

    #[test]
    fn animation_config_breaks_after_record_49_and_ignores_trailing_records() {
        let mut text = String::new();
        append_animation_records(&mut text, (0, 19, 0, 30));
        text.push_str("999 999 999 999\npitch bad\n");

        let config = PlayerAnimationConfig::parse(text.as_bytes(), 20).unwrap();
        assert_eq!(config.clips.len(), 50);
        assert_eq!(config.pitch, 1.0);
    }

    #[test]
    fn animation_config_rejects_missing_and_malformed_fields() {
        let missing = PlayerAnimationConfig::parse(b"1 2 3\n", 20).unwrap_err();
        assert!(matches!(
            missing,
            PlayerAnimationError::MissingValue { field: "FPS", .. }
        ));

        let bad_float =
            PlayerAnimationConfig::parse(b"tagmask \"bone\" \"tag\" nope 2 3 4 5 6\n", 20)
                .unwrap_err();
        assert!(matches!(
            bad_float,
            PlayerAnimationError::InvalidFloat {
                directive: "tagmask",
                field: "forward",
                ..
            }
        ));

        // This helper would normally succeed, so test the negative loop on a direct record stream.
        let mut text = String::new();
        append_animation_records(&mut text, (0, 19, -1, 30));
        let negative_loop = PlayerAnimationConfig::parse(text.as_bytes(), 20).unwrap_err();
        assert!(matches!(
            negative_loop,
            PlayerAnimationError::InvalidLoopingFrames {
                looping_frames: -1,
                ..
            }
        ));
    }

    #[test]
    fn animation_config_rejects_unclosed_quotes_and_unknown_sex() {
        assert!(matches!(
            PlayerAnimationConfig::parse(b"rootanim upper \"spine\n", 20).unwrap_err(),
            PlayerAnimationError::UnterminatedQuote { .. }
        ));
        assert!(matches!(
            PlayerAnimationConfig::parse(b"sex alien\n", 20).unwrap_err(),
            PlayerAnimationError::InvalidSex { .. }
        ));
    }

    #[test]
    fn animation_timing_boundaries_match_qfusion_frame_for_time() {
        let before = gs_frame_for_time(9, 10, 100.0, 5, 8, 0, false);
        assert_eq!(before, (5, 0.0));

        let single = gs_frame_for_time(100, 0, 100.0, 5, 5, 0, false);
        assert_eq!(single, (5, 1.0));

        let finished = gs_frame_for_time(1000, 0, 100.0, 0, 9, 0, false);
        assert_eq!(finished, (usize::MAX, 0.0));

        let forced_loop = gs_frame_for_time(1000, 0, 100.0, 0, 9, 0, true);
        assert_eq!(forced_loop, (1, 0.0));

        let partial_loop = gs_frame_for_time(1300, 0, 100.0, 0, 10, 3, false);
        assert_eq!(partial_loop, (7, 0.0));

        let partial_loop_fraction = gs_frame_for_time(1250, 0, 100.0, 0, 10, 3, false);
        assert_eq!(partial_loop_fraction.0, 9);
        assert_eq!(partial_loop_fraction.1, 0.5);

        let loop_one = gs_frame_for_time(1000, 0, 100.0, 0, 9, 1, false);
        assert_eq!(loop_one.0, 8);
        assert_eq!(loop_one.1, 1.0);

        let fps24 = 1000.0 / 24.0;
        let fps24_boundary = gs_frame_for_time(250, 0, fps24, 0, 49, 0, false);
        assert_eq!(fps24_boundary.0, 6);
        assert_eq!(fps24_boundary.1, 0.0);
    }

    #[test]
    fn animation_base_change_and_identical_base_timing() {
        let mut config = parse_test_animation_config((0, 19, 0, 30));
        config.clips[PlayerAnimation::LegsWalkForward as usize] = PlayerAnimationClip {
            first_frame: 0,
            last_frame: 9,
            looping_frames: 0,
            fps: 10,
            frametime: 100.0,
        };

        let mut state = PlayerAnimationState::default();
        state.set_animation(
            PlayerPart::Lower,
            AnimationChannel::Base,
            PlayerAnimation::LegsWalkForward,
        );
        let first = state.sample(0, &config);
        assert_eq!(first[0].frame, 0);

        state.set_animation(
            PlayerPart::Lower,
            AnimationChannel::Base,
            PlayerAnimation::LegsWalkForward,
        );
        let later = state.sample(1200, &config);
        assert_eq!(later[0].frame, 3);
    }

    #[test]
    fn animation_event_restarts_finishes_and_falls_back_to_base() {
        let mut config = parse_test_animation_config((0, 19, 0, 30));
        let walk = PlayerAnimationClip {
            first_frame: 0,
            last_frame: 9,
            looping_frames: 0,
            fps: 10,
            frametime: 100.0,
        };
        config.clips[PlayerAnimation::LegsWalkForward as usize] = walk;
        config.clips[PlayerAnimation::TorsoPain1 as usize] = walk;

        let mut state = PlayerAnimationState::default();
        state.set_animation(
            PlayerPart::Lower,
            AnimationChannel::Base,
            PlayerAnimation::LegsWalkForward,
        );
        state.set_animation(
            PlayerPart::Upper,
            AnimationChannel::Event,
            PlayerAnimation::TorsoPain1,
        );
        let start = state.sample(0, &config);
        assert_eq!(start[1].frame, 0);

        state.set_animation(
            PlayerPart::Upper,
            AnimationChannel::Event,
            PlayerAnimation::TorsoPain1,
        );
        let restarted = state.sample(500, &config);
        assert_eq!(restarted[1].frame, 0);

        let finished = state.sample(1500, &config);
        assert_eq!(finished[1].frame, 0);
        let after_finish = state.sample(1600, &config);
        assert_eq!(after_finish[1].frame, 0);
    }

    #[test]
    fn animation_pending_death_events_cannot_be_replaced() {
        let mut config = parse_test_animation_config((0, 19, 0, 30));
        config.clips[PlayerAnimation::BothDeath1 as usize] = PlayerAnimationClip {
            first_frame: 0,
            last_frame: 9,
            looping_frames: 0,
            fps: 30,
            frametime: 1000.0 / 30.0,
        };
        config.clips[PlayerAnimation::BothDead1 as usize] = PlayerAnimationClip {
            first_frame: 0,
            last_frame: 9,
            looping_frames: 0,
            fps: 30,
            frametime: 1000.0 / 30.0,
        };
        config.clips[PlayerAnimation::TorsoPain1 as usize] = PlayerAnimationClip {
            first_frame: 10,
            last_frame: 19,
            looping_frames: 0,
            fps: 30,
            frametime: 1000.0 / 30.0,
        };

        let mut immediate = PlayerAnimationState::default();
        immediate.set_animation(
            PlayerPart::Upper,
            AnimationChannel::Event,
            PlayerAnimation::BothDeath1,
        );
        immediate.set_animation_at(
            PlayerPart::Upper,
            AnimationChannel::Event,
            PlayerAnimation::TorsoPain1,
            0,
        );
        let immediate_sample = immediate.sample(100, &config);
        assert_eq!(immediate_sample[1].frame, 0);
        assert_eq!(immediate.sample(200, &config)[1].frame, 3);

        let mut explicit = PlayerAnimationState::default();
        explicit.set_animation_at(
            PlayerPart::Upper,
            AnimationChannel::Event,
            PlayerAnimation::BothDead1,
            0,
        );
        explicit.set_animation(
            PlayerPart::Upper,
            AnimationChannel::Event,
            PlayerAnimation::TorsoPain1,
        );
        let explicit_sample = explicit.sample(100, &config);
        assert_eq!(explicit_sample[1].frame, 3);
    }

    #[test]
    fn animation_set_at_uses_late_timestamp_without_rewinding_base_parts() {
        let mut config = parse_test_animation_config((0, 19, 0, 30));
        config.clips[PlayerAnimation::LegsWalkForward as usize] = PlayerAnimationClip {
            first_frame: 0,
            last_frame: 9,
            looping_frames: 0,
            fps: 10,
            frametime: 100.0,
        };
        config.clips[PlayerAnimation::LegsRunForward as usize] = PlayerAnimationClip {
            first_frame: 10,
            last_frame: 19,
            looping_frames: 0,
            fps: 10,
            frametime: 100.0,
        };
        config.clips[PlayerAnimation::TorsoPain1 as usize] = PlayerAnimationClip {
            first_frame: 0,
            last_frame: 9,
            looping_frames: 0,
            fps: 10,
            frametime: 100.0,
        };

        let mut state = PlayerAnimationState::default();
        state.set_animation_at(
            PlayerPart::Lower,
            AnimationChannel::Base,
            PlayerAnimation::LegsWalkForward,
            0,
        );
        state.set_animation_at(
            PlayerPart::Upper,
            AnimationChannel::Base,
            PlayerAnimation::LegsRunForward,
            100,
        );
        let start = state.sample(200, &config);
        assert_eq!(start[0].frame, 2);
        assert_eq!(start[1].frame, 11);

        state.set_animation_at(
            PlayerPart::Lower,
            AnimationChannel::Base,
            PlayerAnimation::LegsWalkForward,
            500,
        );
        let after = state.sample(700, &config);
        assert_eq!(after[0].frame, 7);
        assert_eq!(after[1].frame, 16);

        state.set_animation_at(
            PlayerPart::Head,
            AnimationChannel::Event,
            PlayerAnimation::TorsoPain1,
            300,
        );
        let late_before_start = state.sample(200, &config);
        assert_eq!(late_before_start[2].frame, 0);
        let late_after_start = state.sample(400, &config);
        assert_eq!(late_after_start[2].frame, 1);
    }

    #[test]
    fn animation_previous_frame_interpolation_tracks_last_frames() {
        let mut config = parse_test_animation_config((0, 19, 0, 30));
        config.clips[PlayerAnimation::LegsWalkForward as usize] = PlayerAnimationClip {
            first_frame: 10,
            last_frame: 19,
            looping_frames: 0,
            fps: 10,
            frametime: 100.0,
        };

        let mut state = PlayerAnimationState::default();
        state.set_animation(
            PlayerPart::Lower,
            AnimationChannel::Base,
            PlayerAnimation::LegsWalkForward,
        );
        let frame0 = state.sample(0, &config)[0];
        assert_eq!(frame0.old_frame, 10);
        assert_eq!(frame0.frame, 10);

        let frame1 = state.sample(100, &config)[0];
        assert_eq!(frame1.old_frame, 10);
        assert_eq!(frame1.frame, 11);

        let frame2 = state.sample(200, &config)[0];
        assert_eq!(frame2.old_frame, 11);
        assert_eq!(frame2.frame, 12);
    }

    #[test]
    fn animation_clear_events_cancels_pending_and_active_events() {
        let config = parse_test_animation_config((0, 19, 0, 30));
        let mut state = PlayerAnimationState::default();
        state.set_animation(
            PlayerPart::Head,
            AnimationChannel::Event,
            PlayerAnimation::TorsoPain1,
        );
        let active = state.sample(0, &config);
        assert_eq!(active[2].frame, 0);

        state.clear_events();
        let cleared = state.sample(100, &config);
        assert_eq!(cleared[2].frame, 0);
    }
}
