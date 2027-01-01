use crate::json::{self, Value};
use std::path::Path;

#[inline]
pub fn mass_to_radius(mass: f64) -> f64 {
    (mass.max(0.0) * 100.0).sqrt()
}

#[inline]
pub fn radius_to_mass(radius: f64) -> f64 {
    (radius * radius) / 100.0
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkersConfig {
    Auto,
    Percent(u32),
    Fixed(usize),
}

impl WorkersConfig {
    pub fn resolve(&self) -> usize {
        let avail = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        match *self {
            WorkersConfig::Auto => avail.saturating_sub(2).max(1),
            WorkersConfig::Percent(pct) => {
                ((avail as f64 * (pct as f64) / 100.0).round() as usize).max(1)
            }
            WorkersConfig::Fixed(n) => n.max(1),
        }
    }
}

#[derive(Clone, Debug)]
pub struct WorldConfig {
    pub name: String,
    pub server_name: String,
    pub width: f64,
    pub height: f64,
    pub seed: u64,
    pub tick_rate: u32,
    pub workers: WorkersConfig,
    pub grid_cell_size: f64,

    pub food_amount: usize,
    pub food_min_mass: f64,
    pub food_max_mass: f64,
    pub food_mass_grow: bool,

    pub virus_amount: usize,
    pub virus_natural_max_amount: usize,
    pub virus_max_amount: usize,
    pub virus_min_mass: f64,
    pub virus_max_mass: f64,
    pub virus_max_popped_mass: f64,
    pub virus_equal_pop_size: bool,
    pub virus_max_cells: usize,
    pub virus_shoot_speed: f64,
    pub virus_pop_split_speed: f64,
    pub virus_push_scale: f64,
    pub feeder_min_mass: f64,
    pub feeder_max_mass: f64,
    pub feeder_spawn_interval_sec: f64,
    pub feeder_spawn_amount: usize,
    pub virus_weights: [u32; 3],

    pub player_min_mass: f64,
    pub player_max_mass: f64,
    pub player_start_mass: f64,
    pub player_min_split_mass: f64,
    pub player_min_eject_mass: f64,
    pub player_max_cells: usize,
    pub player_speed: f64,
    pub player_decay_rate: f64,
    pub player_decay_cap: f64,
    pub player_recombine_sec: f64,
    pub player_disconnect_sec: f64,
    pub player_bot_grow: bool,
    pub max_players: usize,
    pub leaderboard_size: usize,

    pub split_speed: f64,
    pub eject_speed: f64,
    pub eject_mass: f64,
    pub eject_cost: f64,
    pub eject_cooldown_sec: f64,
    pub eject_virus: bool,

    pub eat_ratio: f64,
    pub mobile_physics: bool,
    pub rollback_invuln_sec: f64,
    pub auto_reset_fill_ratio: f64,
    pub auto_reset_hold_sec: f64,
    pub auto_reset_when_no_spawn: bool,
}

impl WorldConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse_json(&text)
    }

    pub fn parse_json(text: &str) -> Result<Self, String> {
        let j = json::parse(text)?;
        let req_str = |k: &str| -> Result<String, String> {
            j.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .ok_or_else(|| format!("missing or invalid {k}"))
        };
        let req_f64 = |k: &str| -> Result<f64, String> {
            j.get(k)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .ok_or_else(|| format!("missing or invalid {k}"))
        };
        let req_pos = |k: &str| -> Result<f64, String> {
            let v = req_f64(k)?;
            if v > 0.0 {
                Ok(v)
            } else {
                Err(format!("{k} must be positive"))
            }
        };
        let req_bool = |k: &str| -> Result<bool, String> {
            j.get(k)
                .and_then(Value::as_bool)
                .ok_or_else(|| format!("missing or invalid {k}"))
        };
        let req_usize = |k: &str| -> Result<usize, String> {
            let v = req_f64(k)?;
            if v.fract() != 0.0 || v > u32::MAX as f64 {
                return Err(format!("invalid integer {k}"));
            }
            Ok(v as usize)
        };
        let req_u64 = |k: &str| -> Result<u64, String> {
            let v = req_f64(k)?;
            if v.fract() != 0.0 {
                return Err(format!("invalid integer {k}"));
            }
            Ok(v as u64)
        };

        let workers = match j.get("workers") {
            Some(Value::String(s)) if s == "auto" => WorkersConfig::Auto,
            Some(Value::String(s)) if s.ends_with('%') => {
                let pct: u32 = s[..s.len() - 1]
                    .parse()
                    .map_err(|_| "missing or invalid workers percentage".to_string())?;
                if pct == 0 || pct > 100 {
                    return Err("workers percentage must be in 1..=100".to_string());
                }
                WorkersConfig::Percent(pct)
            }
            Some(Value::Number(v)) if v.is_finite() && v.fract() == 0.0 && *v >= 1.0 => {
                WorkersConfig::Fixed(*v as usize)
            }
            _ => return Err("missing or invalid workers".to_string()),
        };

        let weights_arr = j
            .get("virusWeights")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing or invalid virusWeights".to_string())?;
        if weights_arr.len() != 3 {
            return Err("virusWeights must have exactly 3 entries".to_string());
        }
        let mut virus_weights = [0u32; 3];
        for (i, v) in weights_arr.iter().enumerate() {
            let num = v
                .as_f64()
                .filter(|x| x.is_finite() && *x >= 0.0 && x.fract() == 0.0 && *x <= u32::MAX as f64)
                .ok_or_else(|| format!("invalid virusWeights[{i}]"))?;
            virus_weights[i] = num as u32;
        }
        let weight_sum: u64 = virus_weights.iter().map(|&w| w as u64).sum();
        if weight_sum == 0 {
            return Err("virusWeights sum must be positive".to_string());
        }

        let cfg = Self {
            name: req_str("name")?,
            server_name: j
                .get("serverName")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| "HOGAR Server".to_string()),
            width: req_pos("width")?,
            height: req_pos("height")?,
            seed: req_u64("seed")?,
            tick_rate: req_usize("tickRate")? as u32,
            workers,
            grid_cell_size: req_pos("gridCellSize")?,
            food_amount: req_usize("foodAmount")?,
            food_min_mass: req_pos("foodMinMass")?,
            food_max_mass: req_pos("foodMaxMass")?,
            food_mass_grow: req_bool("foodMassGrow")?,
            virus_amount: req_usize("virusAmount")?,
            virus_natural_max_amount: req_usize("virusNaturalMaxAmount")?,
            virus_max_amount: req_usize("virusMaxAmount")?,
            virus_min_mass: req_pos("virusMinMass")?,
            virus_max_mass: req_pos("virusMaxMass")?,
            virus_max_popped_mass: req_pos("virusMaxPoppedMass")?,
            virus_equal_pop_size: req_bool("virusEqualPopSize")?,
            virus_max_cells: req_usize("virusMaxCells")?,
            virus_shoot_speed: req_f64("virusShootSpeed")?,
            virus_pop_split_speed: req_f64("virusPopSplitSpeed")?,
            virus_push_scale: req_pos("virusPushScale")?,
            feeder_min_mass: req_pos("feederMinMass")?,
            feeder_max_mass: req_f64("feederMaxMass")?,
            feeder_spawn_interval_sec: req_pos("feederSpawnIntervalSec")?,
            feeder_spawn_amount: req_usize("feederSpawnAmount")?,
            virus_weights,
            player_min_mass: req_pos("playerMinMass")?,
            player_max_mass: req_pos("playerMaxMass")?,
            player_start_mass: req_pos("playerStartMass")?,
            player_min_split_mass: req_pos("playerMinSplitMass")?,
            player_min_eject_mass: req_pos("playerMinEjectMass")?,
            player_max_cells: req_usize("playerMaxCells")?,
            player_speed: req_pos("playerSpeed")?,
            player_decay_rate: req_f64("playerDecayRate")?,
            player_decay_cap: req_f64("playerDecayCap")?,
            player_recombine_sec: req_f64("playerRecombineSec")?,
            player_disconnect_sec: req_f64("playerDisconnectSec")?,
            player_bot_grow: req_bool("playerBotGrow")?,
            max_players: j
                .get("maxPlayers")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && v.fract() == 0.0 && *v >= 1.0 && *v <= u32::MAX as f64)
                .map(|v| v as usize)
                .unwrap_or(1000),
            leaderboard_size: j
                .get("leaderboardSize")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && v.fract() == 0.0 && *v >= 1.0)
                .map(|v| (v as usize).clamp(1, 50))
                .unwrap_or(20),
            split_speed: req_f64("splitSpeed")?,
            eject_speed: req_f64("ejectSpeed")?,
            eject_mass: req_pos("ejectMass")?,
            eject_cost: req_pos("ejectCost")?,
            eject_cooldown_sec: req_f64("ejectCooldownSec")?,
            eject_virus: req_bool("ejectVirus")?,
            eat_ratio: req_pos("eatRatio")?,
            mobile_physics: req_bool("mobilePhysics")?,
            rollback_invuln_sec: req_f64("rollbackInvulnSec")?,
            auto_reset_fill_ratio: j
                .get("autoResetFillRatio")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 1.0)
                .unwrap_or(0.90),
            auto_reset_hold_sec: j
                .get("autoResetHoldSec")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(10.0),
            auto_reset_when_no_spawn: j
                .get("autoResetWhenNoSpawn")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        };

        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.tick_rate == 0 {
            return Err("tickRate must be positive".to_string());
        }
        if self.food_max_mass < self.food_min_mass {
            return Err("foodMaxMass must be >= foodMinMass".to_string());
        }
        if self.virus_max_mass < self.virus_min_mass {
            return Err("virusMaxMass must be >= virusMinMass".to_string());
        }
        if self.virus_amount > self.virus_max_amount {
            return Err("virusAmount must be <= virusMaxAmount".to_string());
        }
        if self.virus_natural_max_amount > self.virus_max_amount {
            return Err("virusNaturalMaxAmount must be <= virusMaxAmount".to_string());
        }
        if self.player_max_cells == 0 {
            return Err("playerMaxCells must be positive".to_string());
        }
        if self.max_players == 0 {
            return Err("maxPlayers must be positive".to_string());
        }
        if self.player_max_mass < self.player_min_mass {
            return Err("playerMaxMass must be >= playerMinMass".to_string());
        }
        if self.player_decay_rate >= 1.0 {
            return Err("playerDecayRate must be < 1.0".to_string());
        }
        if self.eject_cost < self.eject_mass {
            return Err("ejectCost must be >= ejectMass".to_string());
        }
        if self.eat_ratio < 1.0 {
            return Err("eatRatio must be >= 1.0".to_string());
        }
        if !self.auto_reset_fill_ratio.is_finite()
            || self.auto_reset_fill_ratio < 0.0
            || self.auto_reset_fill_ratio > 1.0
        {
            return Err("autoResetFillRatio must be in 0.0..=1.0".to_string());
        }
        if !self.auto_reset_hold_sec.is_finite() || self.auto_reset_hold_sec < 0.0 {
            return Err("autoResetHoldSec must be >= 0.0".to_string());
        }
        Ok(())
    }

    #[inline]
    pub fn dt(&self) -> f64 {
        1.0 / (self.tick_rate as f64)
    }
}

#[derive(Clone, Debug)]
pub struct BotConfig {
    pub enabled: bool,
    pub count: usize,
    pub max_total_players: usize,
    pub decision_interval_sec: f64,
    pub respawn_delay_sec: f64,
    pub vision_radius: f64,
    pub fear_radius: f64,
    pub hunt_radius: f64,
    pub split_ratio: f64,
    pub skin_chance: f64,
}

impl BotConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse_json(&text)
    }

    pub fn parse_json(text: &str) -> Result<Self, String> {
        let j = json::parse(text)?;
        let req_bool = |k: &str| -> Result<bool, String> {
            j.get(k)
                .and_then(Value::as_bool)
                .ok_or_else(|| format!("missing or invalid {k}"))
        };
        let req_f64 = |k: &str| -> Result<f64, String> {
            j.get(k)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .ok_or_else(|| format!("missing or invalid {k}"))
        };
        let req_pos = |k: &str| -> Result<f64, String> {
            let v = req_f64(k)?;
            if v > 0.0 {
                Ok(v)
            } else {
                Err(format!("{k} must be positive"))
            }
        };
        let req_usize = |k: &str| -> Result<usize, String> {
            let v = req_f64(k)?;
            if v.fract() != 0.0 || v > u32::MAX as f64 {
                return Err(format!("invalid integer {k}"));
            }
            Ok(v as usize)
        };
        Ok(Self {
            enabled: req_bool("enabled")?,
            count: req_usize("count")?,
            max_total_players: j
                .get("maxTotalPlayers")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && v.fract() == 0.0 && *v >= 0.0 && *v <= u32::MAX as f64)
                .map(|v| v as usize)
                .unwrap_or(0),
            decision_interval_sec: req_pos("decisionIntervalSec")?,
            respawn_delay_sec: req_f64("respawnDelaySec")?,
            vision_radius: req_pos("visionRadius")?,
            fear_radius: req_pos("fearRadius")?,
            hunt_radius: req_pos("huntRadius")?,
            split_ratio: req_pos("splitRatio")?,
            skin_chance: j
                .get("skinChance")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 1.0))
                .unwrap_or(0.65),
        })
    }
}
