//! Validated, immutable match-start settings. This is not a runtime cvar registry.

use std::{collections::BTreeMap, sync::OnceLock};

use qf_sim::combat::KnockbackScales;

use crate::{
    ServerError, ServerResult,
    gametype::{BOMB_SCRIPT, GametypeProgram, RhaiGametypeHost},
};

/// A setting's type, default and inclusive range.
#[derive(Clone, Debug, PartialEq)]
pub enum CvarKind {
    Bool { default: bool },
    Integer { default: i64, min: i64, max: i64 },
    Float { default: f64, min: f64, max: f64 },
}

/// A gametype-owned setting declared without access to the world.
#[derive(Clone, Debug, PartialEq)]
pub struct CvarDeclaration {
    pub key: String,
    pub unit: String,
    pub kind: CvarKind,
}

/// A validated effective value, with its declared type.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CvarValue {
    Bool(bool),
    Integer(i64),
    Float(f64),
}

/// Operator input consumed when a match is constructed.
#[derive(Clone, Debug, Default)]
pub struct MatchSettings {
    pub(crate) knockback: KnockbackScales,
    overrides: BTreeMap<String, String>,
}

impl MatchSettings {
    pub fn new() -> Self {
        Self::default()
    }

    /// Supplies the legacy typed knockback defaults for this match.
    pub fn with_knockback(knockback: KnockbackScales) -> Self {
        Self {
            knockback,
            ..Self::default()
        }
    }

    /// Adds one explicit override. A key may not be specified twice.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) -> ServerResult<()> {
        let key = key.into();
        validate_key(&key)?;
        if self.overrides.contains_key(&key) {
            return Err(ServerError::new(format!(
                "duplicate startup setting `{key}`"
            )));
        }
        self.overrides.insert(key, value.into());
        Ok(())
    }
}

/// Read-only resolved settings belonging to one match.
#[derive(Clone, Debug)]
pub struct EffectiveSettings {
    declarations: BTreeMap<String, CvarDeclaration>,
    values: BTreeMap<String, CvarValue>,
    legacy: BTreeMap<String, String>,
    mode_keys: Vec<String>,
}

impl EffectiveSettings {
    pub fn get(&self, key: &str) -> Option<CvarValue> {
        self.values.get(key).copied()
    }

    pub fn declaration(&self, key: &str) -> Option<&CvarDeclaration> {
        self.declarations.get(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, CvarValue)> + '_ {
        self.values
            .iter()
            .map(|(key, value)| (key.as_str(), *value))
    }

    pub(crate) fn legacy(&self) -> &BTreeMap<String, String> {
        &self.legacy
    }

    pub(crate) fn mode_values(&self) -> impl Iterator<Item = (&str, CvarValue)> + '_ {
        self.mode_keys
            .iter()
            .map(|key| (key.as_str(), self.values[key]))
    }

    pub(crate) fn mode_declarations(&self) -> Vec<CvarDeclaration> {
        self.mode_keys
            .iter()
            .map(|key| self.declarations[key].clone())
            .collect()
    }

    pub(crate) fn resolve(
        mode: Vec<CvarDeclaration>,
        instagib: bool,
        input: MatchSettings,
    ) -> ServerResult<Self> {
        if mode.len() > 256 {
            return Err(ServerError::new("gametype declares more than 256 settings"));
        }
        let mut declarations = BTreeMap::new();
        for declaration in engine_declarations(instagib, input.knockback) {
            insert_declaration(&mut declarations, declaration)?;
        }
        let mut mode_keys = Vec::with_capacity(mode.len());
        for declaration in mode {
            if declaration.key == "g_allow_falldamage" {
                return Err(ServerError::new(
                    "`g_allow_falldamage` is a read-only legacy value, not a supported setting",
                ));
            }
            mode_keys.push(declaration.key.clone());
            insert_declaration(&mut declarations, declaration)?;
        }
        mode_keys.sort();

        for key in input.overrides.keys() {
            if !declarations.contains_key(key) {
                return Err(ServerError::new(format!("unknown startup setting `{key}`")));
            }
        }
        let mut values = BTreeMap::new();
        for (key, declaration) in &declarations {
            let value = match input.overrides.get(key) {
                Some(raw) => parse_value(declaration, raw)?,
                None => default_value(&declaration.kind),
            };
            values.insert(key.clone(), normalize_engine_value(key, value));
        }

        let mut legacy = legacy_defaults()?.clone();
        legacy.insert("g_allow_falldamage".into(), "1".into());
        for (key, value) in &values {
            legacy.insert(key.clone(), legacy_text(key, *value));
        }
        Ok(Self {
            declarations,
            values,
            legacy,
            mode_keys,
        })
    }
}

fn engine_declarations(instagib: bool, knockback: KnockbackScales) -> Vec<CvarDeclaration> {
    let scale = |key: &str, default: f32| CvarDeclaration {
        key: key.into(),
        unit: "multiplier".into(),
        kind: CvarKind::Float {
            default: f64::from(default),
            min: f64::from(f32::MIN),
            max: f64::from(f32::MAX),
        },
    };
    vec![
        CvarDeclaration {
            key: "g_instagib".into(),
            unit: "flag".into(),
            kind: CvarKind::Bool { default: instagib },
        },
        scale("g_knockback_scale", knockback.global()),
        scale("g_self_knockback", knockback.self_knockback()),
    ]
}

fn insert_declaration(
    declarations: &mut BTreeMap<String, CvarDeclaration>,
    declaration: CvarDeclaration,
) -> ServerResult<()> {
    validate_declaration(&declaration)?;
    if declarations.contains_key(&declaration.key) {
        return Err(ServerError::new(format!(
            "duplicate startup setting declaration `{}`",
            declaration.key
        )));
    }
    declarations.insert(declaration.key.clone(), declaration);
    Ok(())
}

pub(crate) fn validate_declaration(declaration: &CvarDeclaration) -> ServerResult<()> {
    validate_key(&declaration.key)?;
    if declaration.unit.is_empty()
        || declaration.unit.len() > 64
        || declaration.unit.chars().any(char::is_control)
    {
        return Err(ServerError::new(format!(
            "invalid unit for startup setting `{}`",
            declaration.key
        )));
    }
    let valid = match declaration.kind {
        CvarKind::Bool { .. } => true,
        CvarKind::Integer { default, min, max } => min <= default && default <= max,
        CvarKind::Float { default, min, max } => {
            min.is_finite()
                && max.is_finite()
                && default.is_finite()
                && min <= default
                && default <= max
        }
    };
    if !valid {
        return Err(ServerError::new(format!(
            "invalid default or range for startup setting `{}`",
            declaration.key
        )));
    }
    Ok(())
}

fn validate_key(key: &str) -> ServerResult<()> {
    let mut bytes = key.bytes();
    if key.len() > 64
        || !bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        || !bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(ServerError::new(format!(
            "invalid startup setting key `{key}`"
        )));
    }
    Ok(())
}

fn default_value(kind: &CvarKind) -> CvarValue {
    match *kind {
        CvarKind::Bool { default } => CvarValue::Bool(default),
        CvarKind::Integer { default, .. } => CvarValue::Integer(default),
        CvarKind::Float { default, .. } => CvarValue::Float(default),
    }
}

fn parse_value(declaration: &CvarDeclaration, raw: &str) -> ServerResult<CvarValue> {
    let raw = raw.trim();
    let parsed = match declaration.kind {
        CvarKind::Bool { .. } => match raw.to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Some(CvarValue::Bool(true)),
            "0" | "false" | "off" | "no" => Some(CvarValue::Bool(false)),
            _ => None,
        },
        CvarKind::Integer { min, max, .. } => raw
            .parse::<i64>()
            .ok()
            .filter(|value| (min..=max).contains(value))
            .map(CvarValue::Integer),
        CvarKind::Float { min, max, .. } => {
            let value = if matches!(
                declaration.key.as_str(),
                "g_knockback_scale" | "g_self_knockback"
            ) {
                raw.parse::<f32>().ok().map(f64::from)
            } else {
                raw.parse::<f64>().ok()
            };
            value
                .filter(|value| value.is_finite() && *value >= min && *value <= max)
                .map(CvarValue::Float)
        }
    };
    parsed.ok_or_else(|| {
        ServerError::new(format!(
            "invalid value `{raw}` for startup setting `{}`",
            declaration.key
        ))
    })
}

fn normalize_engine_value(key: &str, value: CvarValue) -> CvarValue {
    match (key, value) {
        ("g_knockback_scale" | "g_self_knockback", CvarValue::Float(value)) => {
            CvarValue::Float(f64::from(value as f32))
        }
        (_, value) => value,
    }
}

fn legacy_text(key: &str, value: CvarValue) -> String {
    match value {
        CvarValue::Bool(value) => if value { "1" } else { "0" }.into(),
        CvarValue::Integer(value) => value.to_string(),
        CvarValue::Float(value) if matches!(key, "g_knockback_scale" | "g_self_knockback") => {
            format!("{:?}", value as f32)
        }
        CvarValue::Float(value) => value.to_string(),
    }
}

fn legacy_defaults() -> ServerResult<&'static BTreeMap<String, String>> {
    static DEFAULTS: OnceLock<Result<BTreeMap<String, String>, String>> = OnceLock::new();
    DEFAULTS
        .get_or_init(|| {
            let mut bomb = RhaiGametypeHost::compile(BOMB_SCRIPT).map_err(|e| e.to_string())?;
            let declarations = bomb.settings_schema().map_err(|e| e.to_string())?;
            let mut values = BTreeMap::new();
            for declaration in declarations {
                if matches!(
                    declaration.key.as_str(),
                    "g_bomb_roundtime"
                        | "g_bomb_bombtimer"
                        | "g_bomb_armtime"
                        | "g_bomb_defusetime"
                        | "g_bomb_carriers"
                        | "g_bomb_spawnprotection"
                        | "g_scorelimit"
                        | "g_timelimit"
                ) {
                    validate_declaration(&declaration).map_err(|e| e.to_string())?;
                    values.insert(
                        declaration.key.clone(),
                        legacy_text(&declaration.key, default_value(&declaration.kind)),
                    );
                }
            }
            if values.len() != 8 {
                return Err("built-in Bomb legacy cvar defaults are incomplete".into());
            }
            Ok(values)
        })
        .as_ref()
        .map_err(|error| ServerError::new(error.clone()))
}
