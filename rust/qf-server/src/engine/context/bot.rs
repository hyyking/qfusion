use super::*;

#[derive(Clone, Debug, Default)]
pub(crate) struct BotSnapshot {
    pub(crate) values: BTreeMap<String, ScriptValue>,
    pub(crate) movers: Vec<qf_sim::entities::MoverPose>,
}

pub(crate) struct BotAdapter<'a> {
    pub(crate) snapshot: &'a BotSnapshot,
    pub(crate) world: &'a dyn GameWorld,
    pub(crate) models: &'a dyn GameModels,
    pub(crate) rng: &'a mut Rng,
    decision: BotDecision,
}

impl<'a> BotAdapter<'a> {
    pub(crate) fn new(
        snapshot: &'a BotSnapshot,
        world: &'a dyn GameWorld,
        models: &'a dyn GameModels,
        rng: &'a mut Rng,
    ) -> Self {
        Self {
            snapshot,
            world,
            models,
            rng,
            decision: BotDecision::neutral(),
        }
    }

    pub(crate) fn context(&mut self) -> BotContext<'_> {
        BotContext::new(self)
    }
}

impl BotAccess for BotAdapter<'_> {
    fn call(&mut self, name: &str, args: &[ScriptValue]) -> ServerResult<ScriptValue> {
        use ScriptValue::{Bool, Float, Int, Map, Unit};
        let result =
            match name {
                "slot"
                | "team"
                | "now"
                | "alive"
                | "can_shoot"
                | "is_ready"
                | "can_ready"
                | "health"
                | "armor"
                | "origin"
                | "velocity"
                | "view_angles"
                | "inventory"
                | "team_counts"
                | "teammates"
                | "visible_enemies"
                | "visible_pickups"
                | "visible_projectiles"
                | "hud"
                | "objectives" => {
                    if !args.is_empty() {
                        return Err(ServerError::new(format!("{name} takes no arguments")));
                    }
                    self.snapshot.values.get(name).cloned().ok_or_else(|| {
                        ServerError::new(format!("missing frozen bot observation `{name}`"))
                    })?
                }
                "rand" => {
                    let [ScriptValue::Int(limit)] = args else {
                        return Err(ServerError::new("rand requires one integer"));
                    };
                    if !(1..=1_000_000).contains(limit) {
                        return Err(ServerError::new("rand limit must be in 1..=1000000"));
                    }
                    Int(self.rng.below(*limit as usize) as i64)
                }
                "trace" => {
                    let [start, end, mins, maxs] = args else {
                        return Err(ServerError::new("trace requires four vectors"));
                    };
                    let start = expect_vec3(start, "trace start")?;
                    let end = expect_vec3(end, "trace end")?;
                    let mins = expect_vec3(mins, "trace mins")?;
                    let maxs = expect_vec3(maxs, "trace maxs")?;
                    validate_bounds(mins, maxs)?;
                    let trace = MoverWorld::new(self.world, self.models, &self.snapshot.movers)
                        .trace(start, mins, maxs, end, CONTENTS_SOLID);
                    let mut fields = BTreeMap::new();
                    fields.insert(
                        "fraction".into(),
                        Float(f64::from(trace.fraction.clamp(0.0, 1.0))),
                    );
                    fields.insert("end".into(), vec3_value(trace.end_position));
                    fields.insert("normal".into(), vec3_value(trace.plane_normal));
                    fields.insert("start_solid".into(), Bool(trace.start_solid));
                    Map(fields)
                }
                "los" => {
                    let [start, end] = args else {
                        return Err(ServerError::new("los requires two vectors"));
                    };
                    let start = expect_vec3(start, "los start")?;
                    let end = expect_vec3(end, "los end")?;
                    let trace = MoverWorld::new(self.world, self.models, &self.snapshot.movers)
                        .trace(start, Vec3::ZERO, Vec3::ZERO, end, CONTENTS_SOLID);
                    Bool(trace.fraction >= 1.0)
                }
                "set_move" => {
                    let [forward, right, up, special, zoom] = args else {
                        return Err(ServerError::new("set_move requires five arguments"));
                    };
                    let forward = expect_number(forward, "forward")? as f32;
                    let right = expect_number(right, "right")? as f32;
                    let up = expect_number(up, "up")? as f32;
                    if ![forward, right, up]
                        .into_iter()
                        .all(|v| v.is_finite() && (-1.0..=1.0).contains(&v))
                    {
                        return Err(ServerError::new("movement axes must be in [-1, 1]"));
                    }
                    let special = expect_bool(special, "special")?;
                    let zoom = expect_bool(zoom, "zoom")?;
                    self.decision.walk = WalkCommand {
                        forward,
                        right,
                        up,
                        special,
                        zoom,
                        view_angles: self.decision.walk.view_angles,
                    };
                    Unit
                }
                "set_angles" => {
                    let [pitch, yaw] = args else {
                        return Err(ServerError::new("set_angles requires two arguments"));
                    };
                    let pitch = expect_number(pitch, "pitch")? as f32;
                    let yaw = expect_number(yaw, "yaw")? as f32;
                    if !pitch.is_finite()
                        || !(-90.0..=90.0).contains(&pitch)
                        || !yaw.is_finite()
                        || f64::from(yaw).abs() > 36_000.0
                    {
                        return Err(ServerError::new("view angles are out of range"));
                    }
                    self.decision.walk.view_angles = qf_math::ViewAngles::new(pitch, yaw, 0.0);
                    Unit
                }
                "set_fire" => {
                    let [fire] = args else {
                        return Err(ServerError::new("set_fire requires a boolean"));
                    };
                    let fire = expect_bool(fire, "fire")?;
                    let can_shoot =
                        matches!(self.snapshot.values.get("can_shoot"), Some(Bool(true)));
                    self.decision.weapon.fire = fire && can_shoot;
                    Unit
                }
                "select_weapon" => {
                    let [name] = args else {
                        return Err(ServerError::new("select_weapon requires a name"));
                    };
                    let name = expect_string(name, "weapon")?;
                    self.decision.weapon.select = Some(
                        WeaponId::from_name(&name)
                            .ok_or_else(|| ServerError::new("unknown weapon"))?,
                    );
                    Unit
                }
                "command" => {
                    let [name, command_args] = args else {
                        return Err(ServerError::new("command requires a name and arguments"));
                    };
                    if self.decision.commands.len() >= MAX_COMMANDS {
                        return Err(ServerError::new("bot command limit exceeded"));
                    }
                    let name = expect_string(name, "command name")?;
                    let command_args = expect_string(command_args, "command arguments")?;
                    validate_bot_command(&name, &command_args)?;
                    self.decision
                        .commands
                        .push((name, command_args.trim().to_owned()));
                    Unit
                }
                _ => return Err(ServerError::new(format!("unknown bot API method `{name}`"))),
            };
        Ok(result)
    }

    fn take_decision(&mut self) -> BotDecision {
        std::mem::replace(&mut self.decision, BotDecision::neutral())
    }

    fn discard_decision(&mut self) {
        self.decision = BotDecision::neutral();
    }
}

pub(crate) fn validate_bot_command(name: &str, args: &str) -> ServerResult<()> {
    if name.is_empty()
        || name.len() > 24
        || !name.is_ascii()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || args.len() > 128
        || !args.is_ascii()
        || args
            .bytes()
            .any(|byte| byte.is_ascii_control() || matches!(byte, b';' | b'\\' | b'"' | b'\''))
    {
        return Err(ServerError::new("invalid bot command or arguments"));
    }
    let accepted = match name {
        "ready" | "notready" | "toggleready" | "spectate" | "spec" | "spectator" | "suicide"
        | "drop" => args.trim().is_empty(),
        "join" => matches!(args.trim(), "alpha" | "beta" | "any" | "spec" | "spectator"),
        "carrier" => matches!(args.trim(), "on" | "off" | "0" | "1"),
        "primary" | "secondary" => {
            let words = args.split_ascii_whitespace().collect::<Vec<_>>();
            !words.is_empty()
                && words.len() <= 2
                && words.iter().all(|word| WeaponId::from_name(word).is_some())
        }
        _ => false,
    };
    if accepted {
        Ok(())
    } else {
        Err(ServerError::new(
            "bot command is not allowed or has invalid arguments",
        ))
    }
}
