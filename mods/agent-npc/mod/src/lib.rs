//! agent_npc — шаг 1: проба. Через 5 секунд после старта сервера мод один раз пишет в чат и лог;
//! на сообщение «agent ping» в чате отвечает.
use mod_api::{Flow, Hooks, ServerChatEvent, ServerHost, ServerTickEvent, ServerTickPhase, Text};
use std::sync::atomic::{AtomicU64, Ordering};

static TICKS: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub struct Mod;

#[mod_api::horizon_mod]
impl Hooks for Mod {
    fn server_tick(&self, host: &mut dyn ServerHost, event: &mut ServerTickEvent<'_>) {
        if !matches!(event.phase, ServerTickPhase::ServerTickEnd { .. }) {
            return;
        }
        if TICKS.fetch_add(1, Ordering::Relaxed) + 1 == 100 {
            let _ = host
                .messages()
                .broadcast(Text::literal("agent_npc: мод работает"));
        }
    }

    fn server_chat(&self, _host: &mut dyn ServerHost, event: &mut ServerChatEvent<'_>) -> Flow {
        if event.raw_text.trim().eq_ignore_ascii_case("agent ping") {
            event
                .replies
                .push(Text::literal(format!("привет от agent_npc, {}", event.username)));
        }
        Flow::Continue
    }
}
