//! Проба вехи «Бот-игрок», шаг 1 (временно; уберём, когда проба пройдена).
//! `/agent probe` — рядом с владельцем появляется фальшивый игрок «Bot»: через 2 с ставит
//! булыжник, через 4 с ломает его, затем 5 с идёт по +X шагами телепорта. Каждый итог —
//! строкой в чат (и в лог сервера). `/agent unprobe` — убрать бота.
use mod_api::{
    ENTITY_ITEMS, Hand, HostTransaction, ItemResource, ItemStack, PlayerAction, PlayerRef,
    ServerHost, BlockHit, Identifier,
};

/// UUID бота (свой, не совпадает с игроками).
const BOT_UUID: u128 = 0x0a6e_47b0_7000_4000_8000_0000_0000_0001;
const BOT_NAME: &str = "Bot";

pub struct Probe {
    bot: PlayerRef,
    /// Тиков с начала пробы.
    t: u32,
    /// Куда ставим блок (на землю перед ботом).
    place: [i32; 3],
    start: [f64; 3],
}

fn block_id(host: &mut dyn ServerHost, bot: PlayerRef, pos: [i32; 3]) -> String {
    bot.level(&*host)
        .and_then(|l| l.block(&*host, pos))
        .map(|b| format!("{b:?}"))
        .unwrap_or_else(|| "?".into())
}

/// Создаёт бота рядом с владельцем. Ответ — строка для чата.
pub fn start(host: &mut dyn ServerHost, owner: PlayerRef) -> (Option<Probe>, String) {
    let (Some(level), Some(p)) = (owner.level(&*host), owner.entity().position(&*host)) else {
        return (None, "probe: не вижу, где ты".into());
    };
    let Some(bot) = host.fake_player(level, BOT_UUID, BOT_NAME) else {
        return (None, "probe: fake_player вернул None".into());
    };
    let at = [p[0].floor() + 3.5, p[1].floor(), p[2].floor() + 0.5];
    let tp = bot.entity().teleport_to(host, at, Some([90.0, 30.0]));
    // Булыжник в слот 0 (выбранный слот хотбара).
    let given = bot
        .entity()
        .capability(host, &ENTITY_ITEMS, ())
        .and_then(|items| {
            let id = Identifier::parse("minecraft:cobblestone").ok()?;
            let stack = ItemStack::new(host.item_key(&id)?, 16)?;
            let res = ItemResource::of(&stack);
            host.transaction(|host, tx| Ok::<u32, ()>(items.insert(host, tx, 0, &res, 16))).ok()
        });
    let _ = bot.set_selected_slot(host, 0);
    let fake = bot.is_fake(&*host);
    let pos = bot.entity().position(&*host);
    let place = [at[0].floor() as i32 + 1, at[1] as i32, at[2].floor() as i32];
    let msg = format!(
        "probe: бот создан, is_fake={fake:?}, телепорт={tp}, позиция={pos:?}, булыжник выдан={given:?}"
    );
    (Some(Probe { bot, t: 0, place, start: at }), msg)
}

/// Один тик пробы. `Some(строка)` — сказать в чат; `done` — проба закончена.
pub fn tick(pr: &mut Probe, host: &mut dyn ServerHost) -> (Option<String>, bool) {
    pr.t += 1;
    let bot = pr.bot;
    match pr.t {
        40 => {
            // Клик по верхней грани блока под местом установки.
            let below = [pr.place[0], pr.place[1] - 1, pr.place[2]];
            let hit = BlockHit::new(
                [below[0] as f64 + 0.5, below[1] as f64 + 1.0, below[2] as f64 + 0.5],
                [0, 1, 0],
                false,
            );
            let r = bot.perform_action(
                host,
                PlayerAction::UseOn { hand: Hand::Main, pos: below, hit },
            );
            let b = block_id(host, bot, pr.place);
            let slot = bot.selected_slot(&*host);
            let held = bot
                .entity()
                .capability(host, &ENTITY_ITEMS, ())
                .map(|items| (items.resource(host, 0).is_some(), items.amount(host, 0)));
            (Some(format!("probe: поставить — {r:?}, блок теперь: {b}, слот={slot:?}, слот0(есть, сколько)={held:?}")), false)
        }
        80 => {
            let r = bot.perform_action(host, PlayerAction::BreakBlock { pos: pr.place });
            let b = block_id(host, bot, pr.place);
            (Some(format!("probe: сломать — {r:?}, блок теперь: {b}")), false)
        }
        100..=200 => {
            // Шаг 0,05 блока за тик (1 бл/с) вдоль +Z, в обход поставленного блока.
            let k = (pr.t - 100) as f64;
            let to = [pr.start[0], pr.start[1], pr.start[2] + 0.05 * k];
            let ok = bot.entity().teleport_to(host, to, Some([0.0, 0.0]));
            if pr.t == 100 || pr.t == 200 || !ok {
                let pos = bot.entity().position(&*host);
                return (Some(format!("probe: шаг {k}, телепорт={ok}, позиция={pos:?}")), pr.t == 200);
            }
            (None, false)
        }
        _ => (None, false),
    }
}

pub fn stop(host: &mut dyn ServerHost, bot: PlayerRef) -> bool {
    bot.remove_fake(host)
}

impl Probe {
    pub fn bot(&self) -> PlayerRef {
        self.bot
    }
}
