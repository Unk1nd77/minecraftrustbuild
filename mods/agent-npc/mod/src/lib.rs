//! agent_npc — NPC-агенты, которыми управляет LLM через программу-помощник.
//! Устройство: `route/design.md`. Мод в сеть не ходит: запросы — в `outbox.json`,
//! ответы — из `inbox.json` в папке мира `horizon-mod-data/agent_npc/`.
//! Правило: ни одной паники (паника отключает мод до перезапуска сервера).
use mod_api::serde_json::{self, Value, json};
use mod_api::{
    Command, CommandArgumentValue, CommandSource, ConfigPath, EntityRef, EntityUuid, Flow, Hooks,
    LevelRef, PlayerRef, RegisterCommandsEvent, RunModCommandEvent, ServerChatEvent, ServerHost,
    ServerTickEvent, ServerTickPhase, SpawnReason, Text,
};
use std::sync::Mutex;

mod probe;

/// Владелец по умолчанию (Unk1nd77, из usercache.json сервера); меняется в `config.json`.
const DEFAULT_OWNER: &str = "1063e1ff-05ed-4f18-9bdf-e440c96ace88";
const MOB: &str = "minecraft:iron_golem";
const TAG: &str = "agent_npc:agent";
const NAME_MAX: usize = 16;
const MAX_AGENTS: usize = 5;
const SAY_MAX: usize = 200;
const TEXT_MAX: usize = 300;
/// Раз в сколько тиков ходим и читаем ответы (10 тиков = 0,5 с).
const STEP: u64 = 10;
/// Сколько тиков ждём ответа помощника (40 с: помощник отвечает по очереди, до ~30 с на запрос).
const WAIT: u64 = 40 * 20;
/// Сколько шагов (по 0,5 с) идём по «ко мне», прежде чем сдаться (30 с).
const COME_STEPS: u32 = 60;
/// Сколько шагов подряд голема не видно рядом с владельцем, чтобы счесть его пропавшим (10 с).
const LOST_STEPS: u32 = 20;
const COME_NEAR: f64 = 2.5;
const FOLLOW_STOP: f64 = 3.0;
const FOLLOW_GO: f64 = 4.0;
const FOLLOW_FAR: f64 = 40.0;
/// Радиус поиска пути (у железного голема по умолчанию 16 — дальше `move_to` пути не ищет).
const PATH_RANGE: f64 = 48.0;
/// Застрял: столько шагов подряд (по 0,5 с) голем почти не сдвинулся, хотя должен идти (3 с).
const STUCK_STEPS: u32 = 6;
/// Быстрые команды понимаем только в коротких сообщениях; длинные — модели.
const QUICK_WORDS: usize = 5;
/// Номер, с которого продолжаем, если `counter.json` есть, но не читается (скачок вверх безопасен).
const COUNTER_FALLBACK: u64 = 1 << 40;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Idle,
    Come,
    Follow,
}

struct Agent {
    name: String,
    key: String,
    uuid: u128,
    entity: Option<EntityRef>,
    /// Для какой ссылки уже сняты собственные цели голема (после загрузки чанка они возвращаются).
    stripped: Option<EntityRef>,
    mode: Mode,
    /// Нужно один раз остановить навигацию (после перехода в Idle).
    halt: bool,
    /// Шагов в текущем `come`.
    come_steps: u32,
    /// Шагов подряд, когда голем шёл, но не сдвинулся; где он был шаг назад.
    stuck: u32,
    prev_pos: Option<[f64; 3]>,
    /// Уже сказал «ты далеко» — не повторять.
    away: bool,
    /// Где и в каком мире голем был виден в последний раз.
    last_pos: Option<[f64; 3]>,
    last_level: Option<LevelRef>,
    /// Сколько шагов подряд не находится, хотя владелец рядом.
    missing: u32,
}

impl Agent {
    fn new(name: String, uuid: u128, entity: Option<EntityRef>) -> Agent {
        Agent {
            key: name.to_lowercase(),
            name,
            uuid,
            entity,
            stripped: None,
            mode: Mode::Idle,
            halt: false,
            come_steps: 0,
            stuck: 0,
            prev_pos: None,
            away: false,
            last_pos: None,
            last_level: None,
            missing: 0,
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.away = false;
        self.come_steps = 0;
        self.stuck = 0;
        self.prev_pos = None;
        if mode == Mode::Idle {
            self.halt = true;
        }
    }
}

struct Pending {
    id: u64,
    key: String,
    since: u64,
}

#[derive(Default)]
struct State {
    loaded: bool,
    owner: u128,
    agents: Vec<Agent>,
    next_id: u64,
    pending: Vec<Pending>,
    /// Тексты ждущих запросов: outbox переписывается целиком.
    outbox: Vec<(u64, String, String)>,
    ticks: u64,
    /// Проба бота-игрока (временно).
    probe: Option<probe::Probe>,
    bot: Option<PlayerRef>,
    /// Команда пробы ждёт тика: в ходе игрока сервер не создаёт фальшивых игроков.
    probe_cmd: Option<(bool, PlayerRef)>,
    /// Диагностика (временно): строки в чат на следующем тике.
    diag: Vec<String>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let mut guard = STATE.lock().ok()?;
    let state = guard.get_or_insert_with(State::default);
    Some(f(state))
}

// ---------- мелочи ----------

fn path(name: &str) -> Option<ConfigPath> {
    ConfigPath::new(name).ok()
}

fn exists(host: &mut dyn ServerHost, name: &str) -> bool {
    path(name).is_some_and(|p| matches!(host.world_data_files().stat(&p), Ok(Some(_))))
}

fn read_json(host: &mut dyn ServerHost, name: &str) -> Option<Value> {
    let bytes = host.world_data_files().read(&path(name)?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_json(host: &mut dyn ServerHost, name: &str, value: &Value) {
    if let (Some(p), Ok(bytes)) = (path(name), serde_json::to_vec_pretty(value)) {
        let _ = host.world_data_files().write(&p, &bytes);
    }
}

fn parse_uuid(s: &str) -> Option<u128> {
    let hex: String = s.chars().filter(|c| *c != '-').collect();
    (hex.len() == 32).then(|| u128::from_str_radix(&hex, 16).ok()).flatten()
}

fn uuid_text(u: u128) -> String {
    let h = format!("{u:032x}");
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// Слова сообщения: нижний регистр, только буквы и цифры.
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Невидимые форматирующие знаки (нулевой ширины, смена направления письма).
fn invisible(c: char) -> bool {
    matches!(c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2069 | 0xFEFF)
}

/// Безопасная строка для чата: без `§`, переносов, управляющих и невидимых знаков, не длиннее `max`.
fn clean(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| *c != '§' && !c.is_control() && !invisible(*c))
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

fn valid_name(n: &str) -> bool {
    let len = n.chars().count();
    (1..=NAME_MAX).contains(&len) && n.chars().all(char::is_alphanumeric)
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn say_all(host: &mut dyn ServerHost, line: String) {
    let _ = host.messages().broadcast(Text::literal(line));
}

/// Быстрые команды, без модели: целые слова, в коротком сообщении; выигрывает та, что раньше.
fn quick(rest: &[String]) -> Option<(Mode, &'static str)> {
    if rest.is_empty() || rest.len() > QUICK_WORDS {
        return None;
    }
    const PHRASES: &[(&[&str], Mode, &str)] = &[
        (&["стой"], Mode::Idle, "Стою."),
        (&["стоп"], Mode::Idle, "Стою."),
        (&["замри"], Mode::Idle, "Стою."),
        (&["stop"], Mode::Idle, "Стою."),
        (&["за", "мной"], Mode::Follow, "Иду за тобой!"),
        (&["следуй"], Mode::Follow, "Иду за тобой!"),
        (&["follow"], Mode::Follow, "Иду за тобой!"),
        (&["ко", "мне"], Mode::Come, "Иду!"),
        (&["сюда"], Mode::Come, "Иду!"),
        (&["come"], Mode::Come, "Иду!"),
    ];
    let mut best: Option<(usize, Mode, &'static str)> = None;
    for (phrase, mode, answer) in PHRASES {
        let n = phrase.len();
        if n > rest.len() {
            continue;
        }
        for start in 0..=rest.len() - n {
            if rest[start..start + n].iter().zip(phrase.iter()).all(|(a, b)| a == b) {
                if best.is_none_or(|(s, _, _)| start < s) {
                    best = Some((start, *mode, answer));
                }
                break;
            }
        }
    }
    best.map(|(_, m, a)| (m, a))
}

// ---------- файлы ----------

fn load(state: &mut State, host: &mut dyn ServerHost) {
    state.owner = if exists(host, "config.json") {
        // Файл есть, но испорчен — никому не подчиняемся, а не владельцу по умолчанию.
        read_json(host, "config.json")
            .and_then(|v| v.get("owner").and_then(Value::as_str).and_then(parse_uuid))
            .unwrap_or(0)
    } else {
        write_json(host, "config.json", &json!({ "owner": DEFAULT_OWNER }));
        parse_uuid(DEFAULT_OWNER).unwrap_or(0)
    };
    state.next_id = if exists(host, "counter.json") {
        read_json(host, "counter.json")
            .and_then(|v| v.get("next_id").and_then(Value::as_u64))
            .unwrap_or(COUNTER_FALLBACK)
    } else {
        1
    };
    state.agents.clear();
    if let Some(list) = read_json(host, "agents.json").and_then(|v| v.as_array().cloned()) {
        for a in list {
            if let (Some(name), Some(uuid)) = (
                a.get("name").and_then(Value::as_str),
                a.get("uuid").and_then(Value::as_str).and_then(parse_uuid),
            ) {
                state.agents.push(Agent::new(name.to_string(), uuid, None));
            }
        }
    }
    // Ответы, оставшиеся с прошлого запуска, не выполняем: ждущих запросов в памяти нет.
    state.pending.clear();
    state.outbox.clear();
    write_json(host, "outbox.json", &json!([]));
    state.loaded = true;
}

fn save_agents(state: &State, host: &mut dyn ServerHost) {
    let list: Vec<Value> = state
        .agents
        .iter()
        .map(|a| json!({ "name": a.name, "uuid": uuid_text(a.uuid) }))
        .collect();
    write_json(host, "agents.json", &Value::Array(list));
}

/// Оставляет в outbox только ждущие запросы и переписывает файл.
fn save_outbox(state: &mut State, host: &mut dyn ServerHost) {
    let pending = &state.pending;
    state.outbox.retain(|(id, _, _)| pending.iter().any(|p| p.id == *id));
    let list: Vec<Value> = state
        .outbox
        .iter()
        .map(|(id, agent, text)| json!({ "id": id, "agent": agent, "text": text }))
        .collect();
    write_json(host, "outbox.json", &Value::Array(list));
}

/// Снимает ждущий запрос агента (быстрая команда важнее старого вопроса к модели).
fn drop_pending(state: &mut State, host: &mut dyn ServerHost, key: &str) {
    let before = state.pending.len();
    state.pending.retain(|p| p.key != key);
    if state.pending.len() != before {
        save_outbox(state, host);
    }
}

// ---------- агент в мире ----------

/// Находит голема агента (по ссылке, иначе по UUID) и снимает его собственные цели.
fn find(agent: &mut Agent, host: &mut dyn ServerHost) -> Option<EntityRef> {
    let alive = agent.entity.filter(|e| host.entity_is_valid(*e));
    let entity = match alive {
        Some(e) => e,
        None => {
            let e = host.entity_by_uuid(EntityUuid(agent.uuid))?;
            agent.entity = Some(e);
            e
        }
    };
    if agent.stripped != Some(entity) {
        if let Some(mob) = host.mob(entity) {
            for g in mob.goals(&*host).unwrap_or_default() {
                let _ = mob.remove_goal(host, g.id);
            }
            for g in mob.target_goals(&*host).unwrap_or_default() {
                let _ = mob.remove_target_goal(host, g.id);
            }
            if let Some(living) = host.living(entity) {
                let _ = living.set_attribute_base(host, "minecraft:follow_range", PATH_RANGE);
            }
            agent.stripped = Some(entity);
        }
    }
    Some(entity)
}

fn steer(
    agent: &mut Agent,
    entity: EntityRef,
    owner: Option<PlayerRef>,
    host: &mut dyn ServerHost,
) -> Option<String> {
    let mob = host.mob(entity)?;
    let me = entity.position(&*host)?;
    agent.last_pos = Some(me);
    agent.last_level = entity.level(&*host);
    if agent.halt {
        agent.halt = false;
        let _ = mob.stop(host);
    }
    if agent.mode == Mode::Idle {
        return None;
    }
    let Some(player) = owner else {
        agent.set_mode(Mode::Idle);
        return None;
    };
    let same_world = match (player.level(&*host), agent.last_level) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    };
    if !same_world {
        agent.set_mode(Mode::Idle);
        return Some(format!("<{}> Я в другом мире, жду тебя здесь.", agent.name));
    }
    let target = player.entity().position(&*host)?;
    let d = dist(me, target);
    let _ = mob.look_at(host, target);
    // Без телепорта (решение владельца 25.11): застрял или хозяин далеко — сказать и ждать.
    let walking = match agent.mode {
        Mode::Come => d > COME_NEAR,
        Mode::Follow => d > FOLLOW_GO,
        Mode::Idle => false,
    };
    let moved = agent.prev_pos.map_or(f64::MAX, |p| dist(p, me));
    agent.stuck = if walking && moved < 0.3 { agent.stuck + 1 } else { 0 };
    agent.prev_pos = Some(me);
    if walking && (d > FOLLOW_FAR || agent.stuck >= STUCK_STEPS) {
        let _ = mob.stop(host);
        agent.stuck = 0;
        if !agent.away {
            agent.away = true;
            let why = if d > FOLLOW_FAR { "Ты слишком далеко" } else { "Застрял, не могу пройти" };
            return Some(format!("<{}> {why} — подойди ближе.", agent.name));
        }
        return None;
    }
    agent.away = false;
    match agent.mode {
        Mode::Come => {
            agent.come_steps += 1;
            if d <= COME_NEAR {
                agent.set_mode(Mode::Idle);
            } else if agent.come_steps > COME_STEPS {
                agent.set_mode(Mode::Idle);
                return Some(format!("<{}> Не могу до тебя дойти.", agent.name));
            } else {
                let _ = mob.move_to(host, target, 1.0);
            }
        }
        Mode::Follow => {
            if d <= FOLLOW_STOP {
                let _ = mob.stop(host);
            } else if d > FOLLOW_GO {
                let _ = mob.move_to(host, target, 1.0);
            }
        }
        Mode::Idle => {}
    }
    None
}

fn apply_inbox(state: &mut State, host: &mut dyn ServerHost) -> Vec<String> {
    let mut lines = Vec::new();
    if state.pending.is_empty() {
        return lines;
    }
    let Some(list) = read_json(host, "inbox.json").and_then(|v| v.as_array().cloned()) else {
        return lines;
    };
    let mut changed = false;
    for r in list {
        let Some(id) = r.get("id").and_then(Value::as_u64) else { continue };
        let Some(pos) = state.pending.iter().position(|p| p.id == id) else { continue };
        let key = state.pending.remove(pos).key;
        changed = true;
        let action = r.get("action").and_then(Value::as_str).unwrap_or("none");
        // `<` `>` — чтобы фраза не выглядела репликой другого игрока; слова с `@` — почта.
        let raw = r.get("say").and_then(Value::as_str).unwrap_or("");
        let raw: String = raw.split(' ').filter(|w| !w.contains('@')).collect::<Vec<_>>().join(" ");
        let say = clean(&raw.replace(['<', '>'], ""), SAY_MAX);
        let Some(agent) = state.agents.iter_mut().find(|a| a.key == key) else { continue };
        match action {
            "come" => agent.set_mode(Mode::Come),
            "follow" => agent.set_mode(Mode::Follow),
            "stop" => agent.set_mode(Mode::Idle),
            _ => {}
        }
        if !say.is_empty() {
            lines.push(format!("<{}> {say}", agent.name));
        }
    }
    if changed {
        save_outbox(state, host);
    }
    lines
}

fn tick(state: &mut State, host: &mut dyn ServerHost) -> Vec<String> {
    let mut lines = apply_inbox(state, host);
    // Тайм-аут помощника.
    let now = state.ticks;
    let expired: Vec<String> = state
        .pending
        .iter()
        .filter(|p| now.saturating_sub(p.since) > WAIT)
        .map(|p| p.key.clone())
        .collect();
    if !expired.is_empty() {
        state.pending.retain(|p| now.saturating_sub(p.since) <= WAIT);
        save_outbox(state, host);
        for key in expired {
            if let Some(a) = state.agents.iter().find(|a| a.key == key) {
                lines.push(format!("<{}> Не слышу помощника (он запущен?)", a.name));
            }
        }
    }
    let owner = host.player(state.owner);
    let owner_pos = owner.and_then(|p| p.entity().position(&*host));
    let owner_level = owner.and_then(|p| p.level(&*host));
    let mut lost = Vec::new();
    for (i, agent) in state.agents.iter_mut().enumerate() {
        match find(agent, host) {
            Some(entity) => {
                agent.missing = 0;
                if let Some(line) = steer(agent, entity, owner, host) {
                    lines.push(line);
                }
            }
            None => {
                // Не нашли. Пропавшим считаем, только если владелец 10 с подряд стоит рядом
                // с местом, где голема видели, в том же мире; иначе кусок мира просто не загружен.
                let near = match (agent.last_pos, owner_pos, agent.last_level, owner_level) {
                    (Some(a), Some(b), Some(la), Some(lb)) => la == lb && dist(a, b) < 16.0,
                    _ => false,
                };
                agent.missing = if near { agent.missing + 1 } else { 0 };
                if agent.missing >= LOST_STEPS {
                    lost.push(i);
                }
            }
        }
    }
    if !lost.is_empty() {
        for i in lost.into_iter().rev() {
            let agent = state.agents.remove(i);
            state.pending.retain(|p| p.key != agent.key);
            lines.push(format!(
                "<{}> пропал — призови заново: /agent summon {}",
                agent.name, agent.name
            ));
        }
        save_agents(state, host);
        save_outbox(state, host);
    }
    lines
}

// ---------- хуки ----------

#[derive(Default)]
pub struct Mod;

#[mod_api::horizon_mod]
impl Hooks for Mod {
    fn register_commands(&self, _host: &mut dyn ServerHost, ev: &mut RegisterCommandsEvent<'_>) {
        ev.commands.extend([
            Command::new("agent summon <name:text>"),
            Command::new("agent remove <name:text>"),
            Command::new("agent probe"),
            Command::new("agent unprobe"),
        ]);
    }

    fn run_mod_command(&self, host: &mut dyn ServerHost, ev: &mut RunModCommandEvent<'_>) -> Flow {
        let summon = ev.command.literals.iter().any(|w| w == "summon");
        let remove = ev.command.literals.iter().any(|w| w == "remove");
        let probe_on = ev.command.literals.iter().any(|w| w == "probe");
        let probe_off = ev.command.literals.iter().any(|w| w == "unprobe");
        if probe_on || probe_off {
            // Проба — от владельца или из консоли сервера (тогда бот появляется у владельца).
            let from_player = match ev.source {
                CommandSource::Player { player, .. } => Some(*player),
                CommandSource::Console { .. } => None,
                _ => return Flow::Cancel,
            };
            let reply = with_state(|state| {
                if !state.loaded {
                    load(state, host);
                }
                let player = match from_player {
                    Some(p) if state.owner != 0 && p.uuid() == state.owner => p,
                    Some(_) => return "agent: только владелец.".to_string(),
                    None => match host.player(state.owner) {
                        Some(p) => p,
                        None => return "probe: владельца нет в игре".to_string(),
                    },
                };
                state.probe_cmd = Some((probe_on, player));
                "probe: принято, выполняю в следующем тике".to_string()
            })
            .unwrap_or_default();
            say_all(host, reply);
            return Flow::Cancel;
        }
        if !summon && !remove {
            return Flow::Continue;
        }
        let CommandSource::Player { player, .. } = ev.source else {
            let _ = host.commands().feedback(Text::literal("agent: только для игрока-владельца"));
            return Flow::Cancel;
        };
        let name = match ev.command.argument("name") {
            Some(CommandArgumentValue::String(s)) => s.trim().to_string(),
            _ => String::new(),
        };
        let reply = with_state(|state| {
            if !state.loaded {
                load(state, host);
            }
            if state.owner == 0 || player.uuid() != state.owner {
                return "agent: агенты слушаются только владельца.".to_string();
            }
            let key = name.to_lowercase();
            if remove {
                let Some(i) = state.agents.iter().position(|a| a.key == key) else {
                    return format!("agent: нет агента «{name}».");
                };
                let mut agent = state.agents.remove(i);
                if let Some(e) = find(&mut agent, host) {
                    let _ = e.discard(host);
                }
                drop_pending(state, host, &key);
                save_agents(state, host);
                return format!("agent: «{}» убран.", agent.name);
            }
            if !valid_name(&name) {
                return format!("agent: имя — 1–{NAME_MAX} букв или цифр, без пробелов.");
            }
            if state.agents.len() >= MAX_AGENTS {
                return format!("agent: не больше {MAX_AGENTS} агентов.");
            }
            if state.agents.iter().any(|a| a.key == key) {
                return format!("agent: «{name}» уже есть.");
            }
            let (Some(level), Some(p)) = (player.level(&*host), player.entity().position(&*host))
            else {
                return "agent: не вижу, где ты.".to_string();
            };
            let at = [p[0] + 2.0, p[1], p[2]];
            let Some(e) = level.spawn_mob(host, MOB, at, SpawnReason::Command) else {
                return "agent: не получилось призвать здесь.".to_string();
            };
            let _ = e.set_custom_name(host, Some(Text::literal(name.clone())));
            let _ = e.set_custom_name_visible(host, true);
            let _ = e.add_tag(host, TAG);
            if let Some(mob) = host.mob(e) {
                let _ = mob.set_persistence_required(host);
            }
            let Some(uuid) = e.uuid(host) else {
                let _ = e.discard(host);
                return "agent: не получилось призвать.".to_string();
            };
            let mut agent = Agent::new(name.clone(), uuid, Some(e));
            let _ = find(&mut agent, host);
            state.agents.push(agent);
            save_agents(state, host);
            format!("agent: «{name}» здесь. Пиши в чат: «{name}, привет».")
        })
        .unwrap_or_else(|| "agent: внутренняя ошибка.".to_string());
        let _ = host.commands().feedback(Text::literal(reply));
        Flow::Cancel
    }

    fn server_chat(&self, host: &mut dyn ServerHost, ev: &mut ServerChatEvent<'_>) -> Flow {
        let text = clean(ev.raw_text, TEXT_MAX);
        let all = words(&text);
        let Some(first) = all.first().cloned() else {
            return Flow::Continue;
        };
        let rest_words = all.get(1..).unwrap_or_default().to_vec();
        // Текст после имени (с исходной пунктуацией) — для модели.
        let rest = text
            .char_indices()
            .find(|(_, c)| !c.is_alphanumeric())
            .and_then(|(i, _)| text.get(i..))
            .unwrap_or("")
            .trim_start_matches(|c: char| !c.is_alphanumeric())
            .trim()
            .to_string();
        let sender = ev.player;
        let result = with_state(|state| {
            if !state.loaded {
                load(state, host);
            }
            if state.owner == 0 || sender != state.owner {
                return None;
            }
            let i = state.agents.iter().position(|a| a.key == first)?;
            let agent_key = state.agents[i].key.clone();
            let agent_name = state.agents[i].name.clone();
            if let Some((mode, answer)) = quick(&rest_words) {
                state.agents[i].set_mode(mode);
                drop_pending(state, host, &agent_key);
                return Some(format!("<{agent_name}> {answer}"));
            }
            if state.pending.iter().any(|p| p.key == agent_key) {
                return Some(format!("<{agent_name}> Подожди, я думаю."));
            }
            let id = state.next_id;
            state.next_id += 1;
            write_json(host, "counter.json", &json!({ "next_id": state.next_id }));
            state.pending.push(Pending { id, key: agent_key, since: state.ticks });
            let line = if rest.is_empty() { text.clone() } else { rest.clone() };
            state.outbox.push((id, agent_name.clone(), line));
            save_outbox(state, host);
            Some(format!("<{agent_name}> …думает"))
        })
        .flatten();
        if let Some(line) = result {
            ev.replies.push(Text::literal(line));
        }
        Flow::Continue
    }

    // Временная диагностика бота-клиента (проба SeekerCraft): доходят ли клики по блокам.
    fn left_click_block(&self, host: &mut dyn ServerHost, _ev: &mut mod_api::LeftClickBlockEvent) -> Flow {
        say_all(host, "probe: left_click_block".to_string());
        Flow::Continue
    }

    fn player_break_speed(&self, _host: mod_api::HostSide<'_>, ev: &mut mod_api::PlayerBreakSpeedEvent) -> Flow {
        let line = format!("probe: break_speed pos={:?} orig={} new={}", ev.pos, ev.original_speed, ev.new_speed);
        with_state(|st| st.diag.push(line));
        Flow::Continue
    }

    fn block_break_progress_update(&self, _host: &mut dyn ServerHost, ev: &mut mod_api::BlockBreakProgressUpdateEvent<'_>) {
        let line = format!("probe: progress {} pos={:?} {}", ev.name, ev.pos, ev.progress);
        with_state(|st| st.diag.push(line));
    }

    fn server_tick(&self, host: &mut dyn ServerHost, event: &mut ServerTickEvent<'_>) {
        if !matches!(event.phase, ServerTickPhase::ServerTickEnd { .. }) {
            return;
        }
        let lines = with_state(|state| {
            state.ticks += 1;
            let mut probe_line = Vec::new();
            probe_line.extend(state.diag.drain(..).take(20));
            if let Some((on, player)) = state.probe_cmd.take() {
                if on {
                    let (pr, msg) = probe::start(host, player);
                    if let Some(pr) = &pr {
                        state.bot = Some(pr.bot());
                    }
                    state.probe = pr;
                    probe_line.push(msg);
                } else {
                    state.probe = None;
                    probe_line.push(match state.bot.take() {
                        Some(b) => format!("probe: бот убран={}", probe::stop(host, b)),
                        None => "probe: бота нет".to_string(),
                    });
                }
            }
            if let Some(pr) = state.probe.as_mut() {
                let (line, done) = probe::tick(pr, host);
                probe_line.extend(line);
                if done {
                    state.probe = None;
                }
            }
            if state.ticks % STEP != 0 {
                return probe_line;
            }
            if !state.loaded {
                load(state, host);
            }
            let mut lines = tick(state, host);
            lines.extend(probe_line);
            lines
        })
        .unwrap_or_default();
        for line in lines {
            say_all(host, line);
        }
    }
}
