//! 放置方块 + 打开容器（补齐 3×3 合成 / 熔炼的自主闭环断点）。
//!
//! - `do_place`：把手持物品 item 放到世界坐标 pos 旁（右键放置，需先把该物品选到手中）。
//! - `do_open_container`：打开 pos 处的容器（工作台/熔炉/箱子等），后续 craft_3x3 / smelt 才能操作。

use azalea::BlockPos;
use azalea::container::ContainerHandleRef;
use azalea::prelude::*;
use azalea_registry::builtin::{BlockKind, ItemKind};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::sleep;

/// P164：P163 自动铺支撑的防递归标志。
/// 填充 cobblestone 时置 true，do_place 开头检查并跳过 P163 的递归触发。
static PLACE_FILLING: AtomicBool = AtomicBool::new(false);

use super::inventory::find_hotbar_slot_for as find_hotbar_slot;
/// 把 ItemKind 映射到对应的 BlockKind（用于放置后的方块种类校验）。
/// 大多数放置类物品（工作台/熔炉/箱子/砖块等）的 item id 与 block id 一致。
fn item_to_block_kind(item: &str) -> Option<BlockKind> {
    let id = normalize_item(item);
    BlockKind::from_str(&id).ok()
}

/// 在主背包（非 hotbar）找指定物品的槽位。
/// 用于 place 时：物品刚合成落到主背包，需要先 shift_click 到 hotbar 才能选中放置。
fn find_item_slot_in_main_inventory(inv: &ContainerHandleRef, kind: ItemKind) -> Option<usize> {
    let menu = inv.menu().ok()??;
    let player_range = menu.player_slots_range();
    let hotbar_range = menu.hotbar_slots_range();
    let slots = inv.slots()?;
    for s in player_range {
        if hotbar_range.contains(&s) {
            continue; // 跳过 hotbar
        }
        if let Some(stack) = slots.get(s)
            && !stack.is_empty()
            && stack.kind() == kind
        {
            return Some(s);
        }
    }
    None
}

pub async fn do_place(bot: &Client, item: &str, pos: BlockPos) -> Result<String, String> {
    let kind = ItemKind::from_str(&normalize_item(item))
        .or_else(|_| ItemKind::from_str(item))
        .map_err(|_| format!("未知物品 {item}"))?;

    // P11 修复（2026-07-26）：原代码在最后才检查背包是否有 item，
    // bot 会先走过去、再发现"背包未持有"——浪费一轮往返。
    // 现在：先检查背包（包括 hotbar + 主背包），无则立即报错，避免无谓的 pathfinder 调用。
    // 同时处理"hotbar 已持有但 set_selected_hotbar_slot 失败"的边缘场景。
    let inv_pre = bot
        .get_inventory()
        .map_err(|e| format!("获取背包失败: {e:?}"))?;
    let pre_hotbar = find_hotbar_slot(&inv_pre, kind);
    let pre_main = if pre_hotbar.is_some() {
        None
    } else {
        find_item_slot_in_main_inventory(&inv_pre, kind)
    };
    if pre_hotbar.is_none() && pre_main.is_none() {
        // 背包确实没有此物品——立即报错，避免无谓的走动
        return Err(format!(
            "背包未持有 {item}（无法放置）。\
             建议：1) 先 craft 或 craft_3x3 合成此物品；2) 用 perceive 查看背包确认物品名；\
             3) 若物品已在地面上，用 pickup 拾取后再 place。"
        ));
    }
    drop(inv_pre);

    // P5 关键修复 5：LLM 常给 bot 自己占据的坐标（如 bot 当前位置 +1 高度），
    // 服务端拒绝在 bot bounding box 内放方块 → place 100% 失败。
    // 检测：若 pos 与 bot 自身位置重合（foot 或 head），强制重定位到附近。
    // P159（2026-08-15）：**只排除 foot 格，不排除 head 格**——放头顶（head 格上方）是
    // pillar-up 的合法操作（MC 允许在玩家头顶上方 1 格放方块，玩家站上去上升），
    // 原实现把 head 格也排除导致 pillar-up 永远失败（本会话实测 place 头顶反复被
    // 自动重定位到旁边地面）。foot 格（自己脚下）仍排除：放自己脚下会把自己卡进方块。
    // P159b（2026-08-15）：**head 格 (y+1) 也必须排除**——MC 服务端拒绝在玩家碰撞箱
    // （foot~foot+1.8，即 y 与 y+1 两格）内放置方块。原 P159 只排 foot 导致 bot 站在
    // 目标位置正下方时 place 被服务端静默拒绝（P5 自动重定位乱放），搭传送门/建筑框架
    // 永远无法精确成形。真正的 pillar-up 是放 y+2（头顶上方，玩家跳上去），不受影响。
    let bot_pos = bot.position().ok();
    let pos_blocked_by_bot = if let Some(bp) = bot_pos {
        let bx = bp.x.floor() as i32;
        let by = bp.y.floor() as i32;
        let bz = bp.z.floor() as i32;
        // bot 碰撞箱占据 foot (bx,by,bz) 与 head (bx,by+1,bz)；y+2 及以上允许（pillar-up）
        pos.x == bx && pos.z == bz && (pos.y == by || pos.y == by + 1)
    } else {
        false
    };

    // P5 关键修复 4：LLM 常给无效坐标（已有方块/下方不实心），导致 place 100% 失败。
    // 策略：先试 LLM 给的 pos；若无效（非空气 或 下方不实心 或 bot 自身占据），扫描附近 3 格半径
    // 找一个合法位置（air + 下方 solid），自动用该位置放置。
    // 这样 LLM 只需"大致指个位置"，bot 自己找精确可放点——大幅降低 place 失败率。
    // P11 增强：扫描半径从 3 扩大到 5，覆盖更多地下场景（地下空间狭窄，3 格常找不到合法点）。
    // P163b（2026-08-15）：把「下方空洞」从重定位条件中拆出——pos 是空气但下方空洞时，
    // 保留原 pos，让下方 P163 自动铺 cobblestone 支撑（原位解决），而不是 find_valid_placement_nearby
    // 重定位到偏的位置（搭传送门反复放偏的根因）。只有 pos 非空气或 bot 占位才重定位。
    let mut placement_pos = pos;
    let mut relocated = false;
    let pos_invalid = !is_block_air(bot, pos).await || pos_blocked_by_bot;
    if pos_invalid {
        // LLM 给的位置无效（非空气或 bot 占位），扫描附近（先 3 格，再扩到 5 格）
        let nearby = find_valid_placement_nearby(bot, pos)
            .or_else(|| find_valid_placement_nearby_radius(bot, pos, 5));
        if let Some(np) = nearby {
            placement_pos = np;
            relocated = true;
        }
        // 若 nearby 也找不到，继续用原 pos（下面的检查会给出具体错误）
    }
    // P163b：pos 是空气但下方空洞时，不再重定位（保留原 pos），
    // 交给下方 P163 自动铺 cobblestone 支撑——原位解决，避免放偏。

    // P5 关键修复 1：放置前必须确认 placement_pos 是空气。
    let pos_was_air = is_block_air(bot, placement_pos).await;
    if !pos_was_air {
        let existing = block_kind_at(bot, placement_pos)
            .map(|k| format!("{k:?}"))
            .unwrap_or_else(|| "未知方块".to_string());
        return Err(format!(
            "放置 {item} 于 ({},{},{}) 失败：该位置已有方块 {existing}（不是空气），且附近 5 格内未找到合法放置点。\
             block_interact 无法在已有方块的位置放置新方块。\
             建议：换一个空气位置 place，或先 mine 掉该处方块。",
            placement_pos.x, placement_pos.y, placement_pos.z
        ));
    }

    // P5 关键修复 3：bot 距离过远时 block_interact 会因 reach 检查失败而静默无效。
    // 原代码不检查距离，导致 LLM 给远距离坐标时 place 100% 失败。
    // 现在：距离 > 4.0m 时先用 pathfinder 走到目标旁 1.5m，再放置。
    walk_to_reach_for_place(bot, placement_pos).await;

    // P11 修复（2026-07-26）：原 pre_check 缓存了 pre_main 槽位索引，
    // 但 bot 走动（walk_to_reach_for_place）后背包状态可能变化（拾取/同步），
    // shift_click 缓存的槽位会点错位置——表面 bug 表现为"背包未持有 X"但实际有。
    // 修复：pre_check 只用作"早期失败检测"（true negative），不缓存槽位索引；
    // 真正选中 hotbar 时重新读 inventory 拿最新槽位。
    let slot = {
        let inv = bot
            .get_inventory()
            .map_err(|e| format!("获取背包失败: {e:?}"))?;
        // 先看 hotbar
        if let Some(s) = find_hotbar_slot(&inv, kind) {
            s
        } else {
            // 不在 hotbar，从主背包 shift_click 到 hotbar
            let main_slot = find_item_slot_in_main_inventory(&inv, kind)
                .ok_or_else(|| format!("背包未持有 {item}（无法放置）"))?;
            inv.shift_click(main_slot);
            sleep(Duration::from_millis(200)).await;
            drop(inv);
            let inv2 = bot
                .get_inventory()
                .map_err(|e| format!("移动物品后获取背包失败: {e:?}"))?;
            match find_hotbar_slot(&inv2, kind) {
                Some(s) => s,
                None => {
                    // P16 修复（2026-07-26）：shift_click 失败（hotbar 满）时，
                    // 学习 mineflayer 的 LRU round-robin 策略：选一个 hotbar 槽，
                    // 把目标物品与该槽物品交换（原 hotbar 物品回到主背包）。
                    // mineflayer 源码: lib/plugins/simple_inventory.js::equip()
                    //   destSlot = QUICK_BAR_START + nextQuickBarSlot;
                    //   nextQuickBarSlot = (nextQuickBarSlot + 1) % QUICK_BAR_COUNT;
                    // 这里简化为选第一个 hotbar 槽（slot 36），用 left_click 三步交换。
                    let menu = inv2
                        .menu()
                        .ok()
                        .flatten()
                        .ok_or_else(|| format!("放置 {item} 失败：读取菜单失败"))?;
                    let hotbar_range = menu.hotbar_slots_range();
                    let target_hotbar = *hotbar_range.start();

                    // 找目标物品在主背包的槽位（shift_click 可能已经改变了位置，重新找）
                    let source_slot =
                        find_item_slot_in_main_inventory(&inv2, kind).ok_or_else(|| {
                            format!(
                                "放置 {item} 失败：shift_click 后物品既不在 hotbar 也不在主背包"
                            )
                        })?;

                    eprintln!(
                        "[place] hotbar 满，LRU 交换：source=slot{source_slot} ↔ target=slot{target_hotbar}"
                    );

                    // 三步交换：
                    // 1. left_click(source) 拿起目标物品
                    inv2.left_click(source_slot);
                    sleep(Duration::from_millis(150)).await;
                    // 2. left_click(target_hotbar) 放下目标物品，拿起原 hotbar 物品
                    drop(inv2);
                    let inv3 = bot
                        .get_inventory()
                        .map_err(|e| format!("交换中获取背包失败: {e:?}"))?;
                    inv3.left_click(target_hotbar);
                    sleep(Duration::from_millis(150)).await;
                    // 3. left_click(source) 把原 hotbar 物品放回主背包
                    drop(inv3);
                    let inv4 = bot
                        .get_inventory()
                        .map_err(|e| format!("交换后获取背包失败: {e:?}"))?;
                    inv4.left_click(source_slot);
                    sleep(Duration::from_millis(200)).await;

                    // 验证目标物品现在在 hotbar
                    drop(inv4);
                    let inv5 = bot
                        .get_inventory()
                        .map_err(|e| format!("验证时获取背包失败: {e:?}"))?;
                    find_hotbar_slot(&inv5, kind).ok_or_else(|| {
                        format!("放置 {item} 失败：LRU 交换后物品仍不在 hotbar（交换可能失败）")
                    })?
                }
            }
        }
    };
    bot.set_selected_hotbar_slot(slot);
    // P24 修复（2026-07-27）：原代码 sleep(200ms) 后直接 block_interact，但
    // set_selected_hotbar_slot 的同步链路是：
    //   本地 ECS 事件 → ensure_has_sent_carried_item 系统（下个 tick）→
    //   ServerboundSetCarriedItem 包 → 服务端处理 → bot 主手切换
    // 200ms（4 tick）有时不够，特别是 bevy Update 被其他系统占用时。
    // 更糟：即使服务端切了 slot，hotbar[slot] 内容可能还没同步（shift_click
    // 是 QuickMove，服务端异步处理），导致服务端认为 bot 主手是空手。
    //
    // 修复：用 wait_for_held_item 轮询最多 1.5s，确认主手确实是目标物品
    // 才 block_interact。如果超时，返回明确错误让 LLM 重试。
    if !crate::azalea::wait_for_held_item(bot, kind, 1500).await {
        // 缓存过期兜底：find_hotbar_slot 命中但切槽后主手不对
        // （本地 slots 缓存滞后于服务端，槽内容实际已变），
        // 强制 shift_click 归位到 hotbar 后重试。
        if let Err(e) = crate::azalea::force_hold_in_hotbar(bot, kind).await {
            let held_desc = bot
                .get_held_item()
                .ok()
                .map(|st| {
                    if st.is_empty() {
                        "空手".to_string()
                    } else {
                        format!("{}x{}", st.kind().to_str(), st.count())
                    }
                })
                .unwrap_or_else(|| "无法读取主手".to_string());
            return Err(format!(
                "放置 {item} 失败：set_selected_hotbar_slot({slot}) 后主手仍为 {held_desc}\
                 （期望 {item}）。兜底归位失败: {e}。可能原因：1) 服务端同步延迟（shift_click 移动物品后 hotbar 内容未就绪）；\
                 2) hotbar 槽位内容被其他操作覆盖。建议：稍后重试 place，或先 perceive 确认背包状态。"
            ));
        }
    }

    // P5 关键修复：block_interact(pos) 是「右键点击 pos 处的方块」，
    // 但 pos 是目标空气格——服务端无法右键空气放置方块。
    // 正确做法：右键 pos 下方的实心方块（force_block 机制固定用 Direction::Up，
    // 即「右键方块顶面」），服务端会把新方块放到该方块上方 = pos。
    // 前提：pos.down(1) 必须是实心方块；否则放不上。
    let below = placement_pos.down(1);
    let mut below_solid = is_block_solid(bot, below).await;
    if !below_solid && !PLACE_FILLING.load(Ordering::Relaxed) {
        // P163（2026-08-15）：自动铺 cobblestone 支撑。
        // 根因：搭传送门/建筑时，LLM 给的目标格下方常是空气（洞穴/悬空），
        // place 直接报错"下方不实心"——但 cobblestone 充足时完全可以自动铺底座。
        // 这是"搭传送门最基本功能"的关键：place 应该自主解决下方空洞，
        // 而不是让 LLM 反复试坐标。
        // 实现：从 below 向下找最近的实心方块；若背包有 cobblestone，则把
        // below 到实心面之间的空洞全部用 cobblestone 填满（柱子支撑），
        // 然后放置目标方块。最多填 5 格深（避免掉进深渊）。
        // P164：填充走 do_place 主流程（经 P33 视线 + P25 重试验证），
        // 而非独立的 place_block_direct——后者 block_interact 因视线/时序问题
        // 常放偏（实机验证 P163-P163h 8 次迭代仍未解决）。
        let mut fill_depth = 0;
        let mut cursor = below;
        while fill_depth < 5 && !is_block_solid(bot, cursor).await {
            cursor = cursor.down(1);
            fill_depth += 1;
        }
        if fill_depth < 5 {
            // 找到了实心面（cursor 是实心，cursor.up(1)..=below 是空洞）
            let has_cobble = {
                let cobble_kind = azalea_registry::builtin::ItemKind::Cobblestone;
                bot.get_inventory()
                    .ok()
                    .is_some_and(|inv| count_item_in_inventory(&inv, cobble_kind) > 0)
            };
            if has_cobble {
                // 从下往上填 cobblestone 到 below（最深层空洞在 cursor.up(1)）
                let mut filled = 0u32;
                let mut p = cursor.up(1);
                PLACE_FILLING.store(true, Ordering::Relaxed);
                while p.y <= below.y && filled < 8 {
                    if is_block_air(bot, p).await {
                        // 递归调 do_place 需要 boxing（async fn 递归约束）
                        if Box::pin(do_place(bot, "cobblestone", p)).await.is_ok() {
                            filled += 1;
                        } else {
                            break;
                        }
                    }
                    p = p.up(1);
                }
                PLACE_FILLING.store(false, Ordering::Relaxed);
                if filled > 0 {
                    sleep(Duration::from_millis(200)).await;
                    below_solid = is_block_solid(bot, below).await;
                    if below_solid {
                        eprintln!(
                            "[place] P163：下方空洞，已自动铺 {filled} 格 cobblestone 支撑到 ({},{},{})，继续放置 {item}",
                            below.x, below.y, below.z
                        );
                    }
                }
                // P170：填充 cobblestone 后主手停留在 cobblestone（P164 递归 do_place 铺支撑
                // 结束时主手是 cobblestone），必须重新装备原物品 obsidian，否则后续
                // block_interact 手持 cobblestone → 服务端放 cobblestone 而非 obsidian →
                // verify 失败（实机日志"重试放弃：主手物品已不是 obsidian"）。
                let orig_kind = azalea_registry::builtin::ItemKind::from_str(&normalize_item(item))
                    .or_else(|_| ItemKind::from_str(item))
                    .ok();
                if let Some(okind) = orig_kind
                    && !crate::azalea::wait_for_held_item(bot, okind, 1500).await
                {
                    // 主手不是原物品：尝试从 hotbar 重新装备
                    let _ = crate::azalea::force_hold_in_hotbar(bot, okind).await;
                    let _ = crate::azalea::wait_for_held_item(bot, okind, 1500).await;
                }
            }
        }
    }
    if !below_solid {
        return Err(format!(
            "放置 {item} 于 ({},{},{}) 失败：下方 ({},{},{}) 不是实心方块（已尝试自动铺 cobblestone 支撑但仍失败，可能背包无 cobblestone 或填充被阻）。\
             block_interact 只能右键实心方块的顶面来放置新方块。\
             建议：选一个下方有实心方块的位置 place，或先 place 一个 dirt/stone 做底座。",
            placement_pos.x, placement_pos.y, placement_pos.z, below.x, below.y, below.z
        ));
    }

    // P29 修复（2026-07-27）：距离检查必须用 bot → below，而不是 bot → placement_pos。
    // 原因：block_interact(below) 让 azalea 发 ServerboundUseItemOn 包，服务端做 reach
    // 校验时是针对 below 方块（点击的方块），不是 placement_pos（新方块位置）。
    // below 在 placement_pos 下方 1 格，所以 bot → below 距离 ≈ bot → placement_pos + 1m。
    // 原代码用 placement_pos 算距离，阈值 5.0m，实际 bot → below 已 6.0m，服务端静默拒绝。
    // 错误现象：放置后该处仍为空气，重试 2 次都失败（服务端从未收到有效包）。
    //
    // 同时把阈值从 5.0m 降到 4.5m：vanilla 服务端 reach 阈值约 4.5-5.0m，留 0.5m 余量。
    if let Ok(p) = bot.position() {
        let dx = p.x - (below.x as f64 + 0.5);
        let dy = p.y - (below.y as f64 + 0.5);
        let dz = p.z - (below.z as f64 + 0.5);
        let dist_to_below = (dx * dx + dy * dy + dz * dz).sqrt();
        if dist_to_below > 4.5 {
            return Err(format!(
                "放置 {item} 于 ({},{},{}) 失败：bot 距下方方块 ({},{},{}) {dist_to_below:.1}m 过远（>4.5m，服务端 reach 校验拒绝）。\
                 当前 bot 位置 ({:.1},{:.1},{:.1})。\
                 建议：先 goto 到 ({},{}) 旁 1-2m 再 place（注意 Y 不需要严格对齐，reach 是 3D 距离）。",
                placement_pos.x,
                placement_pos.y,
                placement_pos.z,
                below.x,
                below.y,
                below.z,
                p.x,
                p.y,
                p.z,
                below.x,
                below.z
            ));
        }
    }

    // P25-2 修复（2026-07-27）：放置失败时自动重试一次。
    // 原 code 只 block_interact 一次，若失败直接报错。但实测发现首次放置失败
    // 常因瞬时同步问题（主手刚切换、服务端 reach 校验时序），第二次往往成功。
    // 学习自 mindcraft placeBlock：mindcraft 也只放一次，但 mineflayer 的
    // block_update 事件即时返回。azalea 需要更鲁棒的重试。
    //
    // P29 增强：第二次重试前用 pathfinder 重新走到 below 旁 1.5m。
    // 原因：第一次失败常因 bot 与 below 距离在 reach 边界（4.0-4.5m），
    // 服务端有时拒绝。重新走到 1.5m 内可以确保 reach 通过。
    //
    // P33 本质修复（2026-07-27）：每次 block_interact 前用 bot.look_at 让 bot 看向 below。
    // 原因：azalea 的 block_interact 用 force_block 绕过客户端视线，但服务端
    // 仍然根据 bot 的视线方向（LookDirection）判断 place 位置。如果 bot 没看向
    // below，服务端可能把方块放到别处或拒绝。
    // 错误现象：放置后该处仍为空气（重试 2 次都失败），但 bot 距离、主手、below
    // 都正确——根因就是 bot 视线方向不对。
    // 学习自 mindcraft placeBlock：mineflayer 的 placeBlock 直接用 raytrace 找
    // below 方块，bot 视线天然对准 below。azalea 的 force_block 跳过了视线对齐。
    let expected_block = item_to_block_kind(item);
    let mut placed_ok = false;
    // agent_npc: смотреть в центр опоры — при опоре на уровне глаз луч попадает в боковую
    // грань, и блок ставится сбоку (часто в клетку самого бота → сервер отказывает). Если глаза
    // выше опоры, смотрим в центр её верхней грани: клик приходится сверху, блок встаёт в цель.
    let eye_y = bot.position().map(|p| p.y + 1.62).unwrap_or(f64::MIN);
    let aim_y = if eye_y > below.y as f64 + 1.0 {
        below.y as f64 + 0.999
    } else {
        below.y as f64 + 0.5
    };
    let below_center = azalea::Vec3::new(below.x as f64 + 0.5, aim_y, below.z as f64 + 0.5);
    for attempt in 0..2u8 {
        // P33: 让 bot 看向 below 方块中心，确保服务端 place 校验通过
        bot.look_at(below_center);
        sleep(Duration::from_millis(150)).await; // 等 LookAtEvent 生效
        bot.block_interact(below);
        // 首次等 400ms 让服务端处理（原 200ms 不够，BlockUpdate 包同步需要时间），
        // 重试时等 600ms 让前一次的副作用消散
        sleep(if attempt == 0 {
            Duration::from_millis(400)
        } else {
            Duration::from_millis(600)
        })
        .await;
        placed_ok = verify_block_placed(bot, placement_pos, expected_block).await;
        if placed_ok {
            break;
        }
        if attempt == 0 {
            // 首次失败，重试前重新确认主手物品（可能被其他操作覆盖）
            if !crate::azalea::wait_for_held_item(bot, kind, 800).await {
                eprintln!("[place] 重试放弃：主手物品已不是 {item}（可能被其他操作覆盖）");
                break;
            }
            // P29：重新走到 below 旁 1.5m，确保 reach 通过
            use azalea::pathfinder::goals::RadiusGoal;
            let target = azalea::Vec3::new(
                below.x as f64 + 0.5,
                below.y as f64 + 0.5,
                below.z as f64 + 0.5,
            );
            let goto_fut = bot.goto(RadiusGoal {
                pos: target,
                radius: 1.5,
            });
            let _ = tokio::time::timeout(Duration::from_secs(3), goto_fut).await;
            // 走完后等 200ms 让物理稳定
            sleep(Duration::from_millis(200)).await;
            eprintln!(
                "[place] 放置 {item} 于 ({},{},{}) 首次失败（{}），已重新接近 below 旁 1.5m + look_at 对齐视线，重试一次",
                placement_pos.x,
                placement_pos.y,
                placement_pos.z,
                block_kind_at(bot, placement_pos)
                    .map(|k| format!("{k:?}"))
                    .unwrap_or_else(|| "空气".to_string())
            );
        }
    }
    if placed_ok {
        // P5 关键修复：成功消息必须用 placement_pos（实际放置位置）而非 pos（LLM 原始坐标）。
        // 原 bug：成功消息用 pos，但 placement_pos 可能因自动重定位而不同 →
        // LLM 被告知"已放在 X"但实际在 Y，后续 open(X) 必然失败。
        let relocate_note = if relocated {
            format!(
                "（原坐标 ({},{},{}) 无效，已自动移到附近合法位置）",
                pos.x, pos.y, pos.z
            )
        } else {
            String::new()
        };
        Ok(format!(
            "Action output:\nPlaced {item} at ({},{},{}).{relocate_note}",
            placement_pos.x, placement_pos.y, placement_pos.z
        ))
    } else {
        // 检查 placement_pos 现在是什么方块，给 LLM 更准确的诊断
        let now_kind = block_kind_at(bot, placement_pos)
            .map(|k| format!("{k:?}"))
            .unwrap_or_else(|| "空气".to_string());
        Err(format!(
            "放置 {item} 于 ({},{},{}) 失败——放置后该处为 {now_kind}（期望 {}，已重试 2 次）。\
             可能原因：1) bot 距离过远（>4.5m，reach 检查失败）；2) 服务端拒绝放置（保护区/碰撞）；\
             3) 物品未真正选到手中。建议：先 goto 到目标旁 1-2m，确认 line-of-sight，再 place。",
            placement_pos.x, placement_pos.y, placement_pos.z, item
        ))
    }
}

/// 检查 pos 处方块是否实心（非空气）。
async fn is_block_solid(bot: &Client, pos: BlockPos) -> bool {
    let world = match bot.world() {
        Ok(w) => w,
        Err(_) => return false,
    };
    let world = world.read();
    let state = world.get_block_state(pos).unwrap_or_default();
    !air_like(state)
}

/// 检查 pos 处是否为空气。
async fn is_block_air(bot: &Client, pos: BlockPos) -> bool {
    let world = match bot.world() {
        Ok(w) => w,
        Err(_) => return false,
    };
    let world = world.read();
    let state = world.get_block_state(pos).unwrap_or_default();
    air_like(state)
}

/// P163：统计背包中指定物品的总数（含 hotbar 与主背包）。
fn count_item_in_inventory(inv: &ContainerHandleRef, kind: ItemKind) -> u32 {
    let Some(slots) = inv.slots() else {
        return 0;
    };
    let mut total = 0u32;
    for stack in slots {
        if !stack.is_empty() && stack.kind() == kind {
            total += stack.count().max(0) as u32;
        }
    }
    total
}

/// 读取 pos 处的 BlockKind（空气或读取失败返回 None）。
fn block_kind_at(bot: &Client, pos: BlockPos) -> Option<BlockKind> {
    let world = bot.world().ok()?;
    let world = world.read();
    let state = world.get_block_state(pos)?;
    if state.is_air() {
        return None;
    }
    Some(state.into())
}

/// 验证 pos 处是否变成了期望的方块。
/// `expected` 为 None 时退化为"非空气"判定（向后兼容）。
///
/// P5 关键修复：原代码只 sleep 150ms 后查一次，但服务端同步可能更慢
/// （block_interact 触发事件→bevy 系统→发包→服务端处理→回包→本地世界更新），
/// 导致 verify 误判为失败（实际已放置但本地缓存还没更新）或误判为成功
/// （本地缓存未更新但 verify 不再重查）。改为轮询最多 1 秒（每 100ms 查一次），
/// 一旦看到期望方块就立即返回 true；超时返回 false。
///
/// P25 修复（2026-07-27）：1 秒（10 次）不够，实测 place 失败案例中
/// 服务端同步有时超过 1s（block_interact → ServerboundUseItemOn 包 →
/// 服务端 ACK → BlockUpdate 包 → 本地世界缓存更新）。延长到 2.5 秒（25 次）。
/// 学习自 mindcraft placeBlock：mindcraft sleep 200ms 后单次查，但 mineflayer
/// 的 world 事件比 azalea 更即时（mineflayer 直接监听 block_update 包）。
/// azalea 的 bevy ECS 架构多了一层系统调度，需要更保守的超时。
async fn verify_block_placed(bot: &Client, pos: BlockPos, expected: Option<BlockKind>) -> bool {
    for _ in 0..25 {
        sleep(Duration::from_millis(100)).await;
        let now = block_kind_at(bot, pos);
        let ok = match expected {
            Some(expected_kind) => now == Some(expected_kind),
            None => now.is_some(),
        };
        if ok {
            return true;
        }
    }
    false
}

pub async fn do_open_container(bot: &Client, pos: BlockPos) -> Result<String, String> {
    // P5 修复：先验证 pos 处确实是容器方块，避免无意义地调 open_container_at
    // （服务端对非容器方块调用会返回 Ok(None)，原代码报"无容器或无法打开"，
    // 但 LLM 不知道是位置错了还是 bot 太远）。
    let block_kind = block_kind_at(bot, pos);
    let is_container = match block_kind {
        Some(k) => is_container_block(k),
        None => false,
    };
    // P11 修复（2026-07-26）：bot 经常缓存过期的工作台坐标（如自己挖掉了、
    // 或上次 place 的实际位置与 LLM 记忆不同），导致连续多次 open 失败陷入死循环。
    // 修复：若目标坐标不是容器，扫描附近 5 格半径找任意容器方块（crafting_table/furnace/chest等），
    // 找到则自动用该坐标继续 open，并提示 LLM "已自动重定位到 X"。
    // 这与 do_place 的自动重定位机制对称，避免 LLM 因坐标漂移陷入死循环。
    if !is_container {
        if let Some(nearby) = find_nearby_container_block(bot, pos, 5) {
            let actual_kind = block_kind_at(bot, nearby)
                .map(|k| format!("{k:?}"))
                .unwrap_or_else(|| "容器".to_string());
            let relocated_note = format!(
                "（原坐标 ({},{},{}) 不是容器，已自动在附近 5 格找到 {actual_kind} 于 ({},{},{})）",
                pos.x, pos.y, pos.z, nearby.x, nearby.y, nearby.z
            );
            // 用新坐标重新走 open_container 流程
            return do_open_container_inner(bot, nearby, Some(relocated_note)).await;
        }
        let actual = block_kind
            .map(|k| format!("{k:?}"))
            .unwrap_or_else(|| "空气".to_string());
        return Err(format!(
            "({},{},{}) 处不是容器方块（当前为 {actual}），且附近 5 格内未找到任何容器。容器方块包括：crafting_table / furnace / chest / barrel / shulker_box / blast_furnace / smoker / brewing_stand 等。\
             建议：1) 检查坐标是否正确；2) 重新 place 一个容器后立即 open。",
            pos.x, pos.y, pos.z
        ));
    }
    do_open_container_inner(bot, pos, None).await
}

/// 内部 open 实现：effective_pos 已确认是容器方块。
/// `relocate_note` 用于在成功/失败消息中标注"自动重定位"。
async fn do_open_container_inner(
    bot: &Client,
    effective_pos: BlockPos,
    relocate_note: Option<String>,
) -> Result<String, String> {
    let note = relocate_note.unwrap_or_default();

    // P5 修复：bot 太远时 open_container_at 会卡住或失败。
    // 先用 pathfinder 走到容器旁 1.5m，再检查距离。pathfinder 找不到路时
    // 距离检查仍会报错，让 LLM 知道要先 goto。
    walk_to_reach_for_place(bot, effective_pos).await;
    if let Ok(p) = bot.position() {
        let dx = p.x - (effective_pos.x as f64 + 0.5);
        let dy = p.y - (effective_pos.y as f64 + 0.5);
        let dz = p.z - (effective_pos.z as f64 + 0.5);
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        if dist > 5.0 {
            return Err(format!(
                "bot 距容器 ({},{},{}) {dist:.1}m 过远（>5m，pathfinder 未能走到 reach 范围）。当前 bot 位置 ({:.1},{:.1},{:.1})。{note}\
                 建议：先 goto 到容器旁 1-2m 再 open。",
                effective_pos.x, effective_pos.y, effective_pos.z, p.x, p.y, p.z
            ));
        }
    }

    // P8 关键修复：防止 ContainerHandle 被 drop 导致容器自动关闭。
    // ContainerHandle 的 Drop 会调用 close() 发送关闭包，使得后续工具调用
    // （如 craft_3x3）无法找到已打开的容器。用 std::mem::forget 阻止 Drop，
    // 容器由调用方（close_container_if_open 或新的 ensure_table_open）负责关闭。
    // `open_container_at` starts a BlockPosGoal even when already in reach. A
    // container block is not standable, so tight caves can produce an endless
    // empty-path loop. Interact directly and verify the menu instead.
    bot.look_at(azalea::Vec3::new(
        effective_pos.x as f64 + 0.5,
        effective_pos.y as f64 + 0.5,
        effective_pos.z as f64 + 0.5,
    ));
    sleep(Duration::from_millis(100)).await;
    bot.block_interact(effective_pos);
    for _ in 0..40 {
        if crate::azalea::table_flow::is_container_open(bot) {
            return Ok(format!(
                "已打开容器 ({},{},{}){note}",
                effective_pos.x, effective_pos.y, effective_pos.z
            ));
        }
        sleep(Duration::from_millis(50)).await;
    }
    Err(format!(
        "({},{},{}) 处虽有容器方块，但直接交互后 2 秒内菜单未打开——可能视线被阻挡或服务端拒绝。{note}\
         建议：移动到容器相邻的可站立方块并清理视线后重试。",
        effective_pos.x, effective_pos.y, effective_pos.z
    ))
}

/// 判断方块是否为容器（可被 open_container_at 打开）。
fn is_container_block(k: BlockKind) -> bool {
    use azalea_registry::builtin::BlockKind as B;
    matches!(
        k,
        B::CraftingTable
            | B::Furnace
            | B::BlastFurnace
            | B::Smoker
            | B::Chest
            | B::EnderChest
            | B::Barrel
            | B::ShulkerBox
            | B::WhiteShulkerBox
            | B::OrangeShulkerBox
            | B::MagentaShulkerBox
            | B::LightBlueShulkerBox
            | B::YellowShulkerBox
            | B::LimeShulkerBox
            | B::PinkShulkerBox
            | B::GrayShulkerBox
            | B::LightGrayShulkerBox
            | B::CyanShulkerBox
            | B::PurpleShulkerBox
            | B::BlueShulkerBox
            | B::BrownShulkerBox
            | B::GreenShulkerBox
            | B::RedShulkerBox
            | B::BlackShulkerBox
            | B::BrewingStand
            | B::Dispenser
            | B::Dropper
            | B::Hopper
            | B::Lectern
            | B::SmithingTable
            | B::Stonecutter
            | B::CartographyTable
            | B::Loom
            | B::Grindstone
            | B::Anvil
            | B::ChippedAnvil
            | B::DamagedAnvil
    )
}

use super::inventory::normalize_item_id as normalize_item;

/// P11 新增：扫描 origin 附近 radius 格半径，找最近的容器方块（crafting_table/furnace/chest等）。
///
/// 用于 do_open_container 的 fallback：当 LLM 给的目标坐标不是容器时，
/// 自动在附近找最近的可打开容器，避免 LLM 因坐标漂移/记忆错误陷入 open→fail→open→fail 死循环。
///
/// 返回最近的容器 BlockPos；找不到返回 None。
fn find_nearby_container_block(bot: &Client, origin: BlockPos, radius: i32) -> Option<BlockPos> {
    let world = bot.world().ok()?;
    let world = world.read();
    let mut candidates: Vec<(i32, BlockPos)> = Vec::new();
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                if dx == 0 && dy == 0 && dz == 0 {
                    continue; // 跳过 origin 本身（已确认不是容器）
                }
                let pos = BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz);
                let kind = world.get_block_state(pos).map(|s| s.into());
                if let Some(bk) = kind
                    && is_container_block(bk)
                {
                    // 曼哈顿距离作优先级，距离近的优先
                    let dist = dx.abs() + dy.abs() + dz.abs();
                    candidates.push((dist, pos));
                }
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|(d, _)| *d);
    candidates.first().map(|(_, p)| *p)
}

/// P11 新增：在 origin 附近 radius 格半径内扫描一个合法放置点（air + 下方 solid）。
///
/// 与 `find_valid_placement_nearby` 相同，但允许自定义扫描半径。
/// 用于 3 格半径找不到时的扩大搜索（地下空间狭窄，常需要 5 格）。
fn find_valid_placement_nearby_radius(
    bot: &Client,
    origin: BlockPos,
    radius: i32,
) -> Option<BlockPos> {
    let world = bot.world().ok()?;
    let world = world.read();
    let bot_pos = bot.position().ok();
    let (bot_x, bot_y, bot_z) = if let Some(bp) = bot_pos {
        (
            bp.x.floor() as i32,
            bp.y.floor() as i32,
            bp.z.floor() as i32,
        )
    } else {
        (i32::MIN, i32::MIN, i32::MIN)
    };
    let mut candidates: Vec<(i32, BlockPos)> = Vec::new();
    for dy in -radius..=radius {
        let y = origin.y + dy;
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                if dx == 0 && dz == 0 && dy == 0 {
                    continue;
                }
                let pos = BlockPos::new(origin.x + dx, y, origin.z + dz);
                // 排除 bot 自身占据的 foot+head 格（碰撞箱在 y~y+1.8，两格都不能放）
                if pos.x == bot_x && pos.z == bot_z && (pos.y == bot_y || pos.y == bot_y + 1) {
                    continue;
                }
                let is_air = world
                    .get_block_state(pos)
                    .map(|s| s.is_air())
                    .unwrap_or(false);
                if !is_air {
                    continue;
                }
                let below = pos.down(1);
                let below_solid = world
                    .get_block_state(below)
                    .map(|s| !s.is_air())
                    .unwrap_or(false);
                if below_solid {
                    let dist = dx.abs() + dz.abs() + dy.abs();
                    candidates.push((dist, pos));
                }
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|(d, _)| match *d {
        2 => 0,
        3 => 1,
        1 => 2,
        4 => 3,
        5 => 4,
        _ => 5,
    });
    candidates.first().map(|(_, p)| *p)
}

/// P5 新增：在 origin 附近（3 格半径内）扫描一个合法放置点（air + 下方 solid）。
///
/// 当 LLM 给的 pos 无效（非空气 / 下方不实心 / bot 自身占据）时调用本函数自动重定位。
/// 扫描顺序：先同层周围 3 格，再上下层。返回 None 表示附近找不到合法点。
///
/// **P5 修复**：排除 bot 自身占据的 foot+head 两格，避免选到 bot 自己位置。
fn find_valid_placement_nearby(bot: &Client, origin: BlockPos) -> Option<BlockPos> {
    // 注意：这里用同步世界读取，不能 .await；放到 spawn_blocking 或直接同步读。
    // azalea 的 world() 返回 RwLockReadGuard，可以同步读。
    let world = bot.world().ok()?;
    let world = world.read();
    // bot 当前占据的格（foot + head）
    let bot_pos = bot.position().ok();
    let (bot_x, bot_y, bot_z) = if let Some(bp) = bot_pos {
        (
            bp.x.floor() as i32,
            bp.y.floor() as i32,
            bp.z.floor() as i32,
        )
    } else {
        (i32::MIN, i32::MIN, i32::MIN) // 无法读取时不会匹配任何位置
    };
    let mut candidates: Vec<(i32, BlockPos)> = Vec::new();
    for dy in &[0, 1, -1] {
        let y = origin.y + dy;
        for dx in -3..=3 {
            for dz in -3..=3 {
                if dx == 0 && dz == 0 && *dy == 0 {
                    continue; // 跳过 origin 本身（已知无效）
                }
                let pos = BlockPos::new(origin.x + dx, y, origin.z + dz);
                // 排除 bot 自身占据的 foot+head 格（碰撞箱在 y~y+1.8，两格都不能放）
                if pos.x == bot_x && pos.z == bot_z && (pos.y == bot_y || pos.y == bot_y + 1) {
                    continue;
                }
                let is_air = world
                    .get_block_state(pos)
                    .map(|s| s.is_air())
                    .unwrap_or(false);
                if !is_air {
                    continue;
                }
                let below = pos.down(1);
                let below_solid = world
                    .get_block_state(below)
                    .map(|s| !s.is_air())
                    .unwrap_or(false);
                if below_solid {
                    // 距离 origin 曼哈顿距离作优先级，距离 2 最佳（不太近也不太远）
                    let dist = dx.abs() + dz.abs() + dy.abs();
                    candidates.push((dist, pos));
                }
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    // 优先距离 2（origin 旁边一格），次选距离 3，再次选距离 1
    candidates.sort_by_key(|(d, _)| match *d {
        2 => 0,
        3 => 1,
        1 => 2,
        _ => 3,
    });
    candidates.first().map(|(_, p)| *p)
}

/// P5 新增：用 pathfinder 把 bot 走到 pos 旁 1.5m 内（reach 范围内）。
///
/// 用于 do_place 前置：LLM 常给远距离坐标 place，原代码不走路，
/// block_interact 因 reach 检查失败而静默无效，导致 place 100% 失败。
/// 最多等 5 秒，超时也不报错（让后续距离检查自己判定）。
async fn walk_to_reach_for_place(bot: &Client, pos: BlockPos) {
    use azalea::Vec3;
    use azalea::pathfinder::goals::RadiusGoal;
    let p = match bot.position() {
        Ok(p) => p,
        Err(_) => return,
    };
    let dx = p.x - pos.x as f64;
    let dy = p.y - pos.y as f64;
    let dz = p.z - pos.z as f64;
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    // 已经在 reach 范围内（<4m），不需要走
    if dist < 4.0 {
        return;
    }
    // 用 RadiusGoal 走到 pos 旁 1.5m 范围
    let target = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    let goto_fut = bot.goto(RadiusGoal {
        pos: target,
        radius: 1.5,
    });
    let _ = tokio::time::timeout(Duration::from_secs(5), goto_fut).await;
}

// ── agent_npc: план стройки заранее ────────────────────────────────────────────
//
// `plan_build` смотрит на мир до первого блока: порядок (снизу вверх), где нужны временные
// опоры (столбик до грунта под блоком, которому не на что встать), какие клетки надо
// расчистить (трава, цветы), каких материалов не хватает. Ничего не ставит.

/// Растения и прочее, что игрок ставит «поверх» (в Minecraft — replaceable).
fn is_replaceable_name(name: &str) -> bool {
    let n = name.trim_start_matches("minecraft:");
    matches!(
        n,
        "short_grass" | "tall_grass" | "fern" | "large_fern" | "dead_bush" | "leaf_litter"
            | "short_dry_grass" | "tall_dry_grass" | "bush" | "snow" | "vine" | "glow_lichen"
            | "dandelion" | "poppy" | "blue_orchid" | "allium" | "azure_bluet" | "red_tulip"
            | "orange_tulip" | "white_tulip" | "pink_tulip" | "oxeye_daisy" | "cornflower"
            | "lily_of_the_valley" | "wildflowers" | "pink_petals" | "seagrass" | "water"
    )
}

fn kind_name_at(bot: &Client, pos: BlockPos) -> Option<String> {
    block_kind_at(bot, pos).map(|k| k.to_str().to_string())
}

/// Клетка годится как опора снизу: в мире твёрдый блок (не растение) или блок из плана раньше.
fn supports(bot: &Client, pos: BlockPos, planned: &std::collections::HashSet<BlockPos>) -> bool {
    planned.contains(&pos) || kind_name_at(bot, pos).is_some_and(|n| !is_replaceable_name(&n))
}

pub async fn plan_build(bot: &Client, blocks: Vec<(BlockPos, String)>) -> String {
    use std::collections::{BTreeMap, HashSet};
    const MAX_SUPPORT_DEPTH: i32 = 6;
    let mut order: Vec<(BlockPos, String)> = blocks;
    // снизу вверх, внутри слоя — по порядку координат (стены ровными рядами)
    order.sort_by_key(|(p, _)| (p.y, p.x, p.z));
    let targets: HashSet<BlockPos> = order.iter().map(|(p, _)| *p).collect();
    let mut errors: Vec<String> = Vec::new();
    let mut clear: Vec<serde_json::Value> = Vec::new();
    let mut steps: Vec<serde_json::Value> = Vec::new();
    let mut need: BTreeMap<String, u32> = BTreeMap::new();
    let mut planned: HashSet<BlockPos> = HashSet::new();
    let mut support_cells: Vec<BlockPos> = Vec::new();

    for (p, block) in &order {
        let id = normalize_item(block);
        // жидкость — источник, ставится ведром; опоры и расчистку цикл стройки решает сам
        if let Some(f) = fluid_of(&id) {
            let bucket = if f == BlockKind::Water { "water_bucket" } else { "lava_bucket" };
            if !is_source(state_at(bot, *p), f) {
                steps.push(serde_json::json!({"x": p.x, "y": p.y, "z": p.z, "block": id, "temp": false}));
                *need.entry(bucket.to_string()).or_default() += 1;
            }
            planned.insert(*p);
            continue;
        }
        if ItemKind::from_str(&id).is_err() {
            errors.push(format!("неизвестный блок {block} в ({},{},{})", p.x, p.y, p.z));
            continue;
        }
        match kind_name_at(bot, *p) {
            Some(n) if n.trim_start_matches("minecraft:") == id.trim_start_matches("minecraft:") => {
                planned.insert(*p); // уже стоит что нужно
                continue;
            }
            Some(n) if is_replaceable_name(&n) => {
                clear.push(serde_json::json!({"x": p.x, "y": p.y, "z": p.z, "was": n}));
            }
            Some(n) => {
                errors.push(format!("клетка ({},{},{}) занята: {n}", p.x, p.y, p.z));
                continue;
            }
            None => {}
        }
        // опора снизу: если нет — столбик временных блоков до грунта
        let below = p.down(1);
        if !supports(bot, below, &planned) {
            let mut col = Vec::new();
            let mut c = below;
            while !supports(bot, c, &planned) && col.len() < MAX_SUPPORT_DEPTH as usize {
                if targets.contains(&c) {
                    break; // под ним сам будет блок постройки — он встанет раньше по порядку
                }
                col.push(c);
                c = c.down(1);
            }
            if !supports(bot, c, &planned) && !targets.contains(&c) {
                errors.push(format!(
                    "под ({},{},{}) пусто глубже {MAX_SUPPORT_DEPTH} блоков — опору не поставить",
                    p.x, p.y, p.z
                ));
                continue;
            }
            for s in col.into_iter().rev() {
                if let Some(n) = kind_name_at(bot, s)
                    && is_replaceable_name(&n)
                {
                    clear.push(serde_json::json!({"x": s.x, "y": s.y, "z": s.z, "was": n}));
                }
                steps.push(serde_json::json!({"x": s.x, "y": s.y, "z": s.z, "block": "", "temp": true}));
                planned.insert(s);
                support_cells.push(s);
            }
        }
        steps.push(serde_json::json!({"x": p.x, "y": p.y, "z": p.z, "block": id, "temp": false}));
        *need.entry(id.clone()).or_default() += 1;
        planned.insert(*p);
    }

    // инвентарь: что есть
    let mut have: BTreeMap<String, u32> = BTreeMap::new();
    if let Ok(inv) = bot.get_inventory() {
        for id in need.keys() {
            if let Ok(k) = ItemKind::from_str(id) {
                have.insert(id.clone(), count_item_in_inventory(&inv, k));
            }
        }
        // материал опор: что из дешёвого есть сверх нужного постройке
        let supports_n = support_cells.len() as u32;
        let mut filler = String::new();
        if supports_n > 0 {
            for cand in ["dirt", "cobblestone", "cobbled_deepslate", "netherrack", "oak_planks", "birch_planks"] {
                if let Ok(k) = ItemKind::from_str(cand) {
                    let n = count_item_in_inventory(&inv, k);
                    if n >= need.get(cand).copied().unwrap_or(0) + supports_n {
                        filler = cand.to_string();
                        break;
                    }
                }
            }
            if filler.is_empty() {
                errors.push(format!(
                    "для {supports_n} временных опор нет материала (земля/булыжник/доски)"
                ));
            } else {
                for s in steps.iter_mut() {
                    if s["temp"] == true {
                        s["block"] = serde_json::Value::String(filler.clone());
                    }
                }
            }
        }
    }
    let missing: BTreeMap<String, u32> = need
        .iter()
        .filter_map(|(id, n)| {
            let h = have.get(id).copied().unwrap_or(0);
            (h < *n).then(|| (id.clone(), n - h))
        })
        .collect();
    serde_json::json!({
        "steps": steps,
        "clear": clear,
        "need": need,
        "have": have,
        "missing": missing,
        "supports": support_cells.len(),
        "errors": errors,
    })
    .to_string()
}

// ── agent_npc: обзор стройплощадки ─────────────────────────────────────────────
//
// Модели мало «пары блоков вокруг»: строя, она должна видеть площадку целиком. Карта —
// слои по высоте (снизу вверх), в каждом строки — z (север сверху), столбцы — x (запад
// слева); у каждого вида блока своя буква, легенда — внизу. Так делают Mindcraft
// (`getNearbyBlocks` + описание окружения) и строители по схемам (слои), но компактно.

/// Текстовая карта площадки вокруг `center`: радиус ≤8 по горизонтали, слои center.y-below..=center.y+above (≤10).
pub fn site_view(bot: &Client, center: BlockPos, radius: i32, below: i32, above: i32) -> String {
    let r = radius.clamp(1, 8);
    let (below, above) = (below.clamp(0, 6), above.clamp(0, 8));
    let world = match bot.world() {
        Ok(w) => w,
        Err(_) => return "мир не загружен".to_string(),
    };
    let world = world.read();
    let me = bot.position().ok().map(|p| (p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32));
    let mut legend: Vec<(String, char)> = Vec::new();
    const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut letter_for = |name: &str, legend: &mut Vec<(String, char)>| -> char {
        let fixed = match name {
            "water" => Some('~'),
            "lava" => Some('!'),
            "air" | "cave_air" | "void_air" => Some('.'),
            _ => None,
        };
        if let Some(c) = fixed {
            return c;
        }
        if let Some((_, c)) = legend.iter().find(|(n, _)| n == name) {
            return *c;
        }
        let c = LETTERS.chars().nth(legend.len()).unwrap_or('?');
        legend.push((name.to_string(), c));
        c
    };
    let mut out = format!(
        "Площадка: центр ({},{},{}), x {}..{} (слева→направо), z {}..{} (сверху→вниз). \
         . воздух, ~ вода, ! лава, @ ты, ? не загружено.\n",
        center.x, center.y, center.z, center.x - r, center.x + r, center.z - r, center.z + r
    );
    for y in (center.y - below)..=(center.y + above) {
        out.push_str(&format!("y={y}:\n"));
        for z in (center.z - r)..=(center.z + r) {
            let mut row = String::new();
            for x in (center.x - r)..=(center.x + r) {
                if me.is_some_and(|(mx, my, mz)| mx == x && mz == z && (my == y || my + 1 == y)) {
                    row.push('@');
                    continue;
                }
                let ch = match world.get_block_state(BlockPos::new(x, y, z)) {
                    None => '?',
                    Some(st) if st.is_air() => '.',
                    Some(st) => {
                        let k: BlockKind = st.into();
                        let name = k.to_str().trim_start_matches("minecraft:").to_string();
                        letter_for(&name, &mut legend)
                    }
                };
                row.push(ch);
            }
            out.push_str(&row);
            out.push('\n');
        }
    }
    out.push_str("Легенда: ");
    let parts: Vec<String> = legend.iter().map(|(n, c)| format!("{c}={n}")).collect();
    out.push_str(&parts.join(", "));
    out
}

// ── agent_npc: точная установка (стройка по схеме) ─────────────────────────────
//
// `place_exact` ставит ровно в клетку: без переноса «рядом» и без автоподсыпки (это делает
// цикл стройки сам, видя всю схему). Где стоять — `PlaceGoal` (не в клетке, не в ещё не
// построенных клетках, грань опоры видна лучом с глаз). Клик — по видимой грани опоры
// (`block_interact_face`), жидкость — ведром (пакет UseItem по взгляду на ту же грань).
// Идеи: mineflayer-builder / GoalPlaceBlock (MIT), Mindcraft placeBlock (MIT), Baritone (идеи).

use azalea::core::direction::Direction;
use azalea::pathfinder::PathfinderOpts;
use azalea::pathfinder::goals::{FluidReachGoal, PlaceGoal, ReachBlockPosGoal};
use std::collections::HashSet;

/// Жидкость в схеме: "water"/"lava" (или ведро с ней).
pub fn fluid_of(item: &str) -> Option<BlockKind> {
    match item.trim_start_matches("minecraft:") {
        "water" | "water_bucket" => Some(BlockKind::Water),
        "lava" | "lava_bucket" => Some(BlockKind::Lava),
        _ => None,
    }
}

fn state_at(bot: &Client, pos: BlockPos) -> Option<azalea::block::BlockState> {
    let world = bot.world().ok()?;
    let w = world.read();
    w.get_block_state(pos)
}

fn name_of(st: Option<azalea::block::BlockState>) -> String {
    match st {
        None => "unloaded".into(),
        Some(s) if s.is_air() => "air".into(),
        Some(s) => {
            let k: BlockKind = s.into();
            k.to_str().trim_start_matches("minecraft:").to_string()
        }
    }
}

fn is_fluid_name(n: &str) -> bool {
    matches!(n, "water" | "lava" | "bubble_column")
}

/// Источник жидкости `kind` (уровень 0).
fn is_source(st: Option<azalea::block::BlockState>, kind: BlockKind) -> bool {
    let Some(s) = st else { return false };
    let k: BlockKind = s.into();
    k == kind && azalea::block::fluid_state::FluidState::from(s).amount == 8
}

/// Клетку можно занять: воздух, трава/снег/цветы, жидкость.
fn is_free_name(n: &str) -> bool {
    n == "air" || n == "cave_air" || is_replaceable_name(n) || is_fluid_name(n)
}

/// Годится опорой для клика: твёрдый блок, не растение, не жидкость, не «открывашка».
fn is_support_state(st: Option<azalea::block::BlockState>) -> bool {
    let Some(s) = st else { return false };
    if s.is_air() {
        return false;
    }
    let k: BlockKind = s.into();
    let n = k.to_str().trim_start_matches("minecraft:");
    !(is_free_name(n) || is_container_block(k) || n.ends_with("_door") || n.ends_with("_trapdoor")
        || n.ends_with("_button") || n.ends_with("_fence_gate") || n == "lever" || n.ends_with("_bed")
        || n.ends_with("_sign") || n == "torch" || n == "wall_torch" || n == "ladder")
}

/// Совпадает ли мир со схемой: dirt≈grass_block; жидкость — только источник; воздух — и
/// трава/снег. Свойства блоков пока не сравниваем.
pub fn cell_matches(st: Option<azalea::block::BlockState>, want: &str) -> bool {
    let want = normalize_item(want);
    let want = want.trim_start_matches("minecraft:");
    if let Some(f) = fluid_of(want) {
        return is_source(st, f);
    }
    let now = name_of(st);
    if want == "air" {
        return now == "air" || now == "cave_air" || is_replaceable_name(&now);
    }
    now == want
        || (want == "dirt" && now == "grass_block")
        || (want == "grass_block" && now == "dirt")
}

/// Опоры клетки: (сосед, его грань к клетке) — низ, бока, верх.
fn support_faces(bot: &Client, pos: BlockPos) -> Vec<(BlockPos, Direction)> {
    let mut out = Vec::new();
    for d in [
        Direction::Down,
        Direction::North,
        Direction::South,
        Direction::West,
        Direction::East,
        Direction::Up,
    ] {
        let r = pos.offset_with_direction(d);
        if is_support_state(state_at(bot, r)) {
            out.push((r, d.opposite()));
        }
    }
    out
}

fn feet(bot: &Client) -> Option<BlockPos> {
    bot.position()
        .ok()
        .map(|p| BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32))
}

/// Тело бота (0.6×1.8) задевает клетку?
fn body_hits(bot: &Client, pos: BlockPos) -> bool {
    let Ok(p) = bot.position() else { return false };
    let (x0, y0, z0) = (pos.x as f64, pos.y as f64, pos.z as f64);
    p.x + 0.3 > x0 && p.x - 0.3 < x0 + 1.0 && p.z + 0.3 > z0 && p.z - 0.3 < z0 + 1.0
        && p.y + 1.8 > y0 && p.y < y0 + 1.0
}

/// Взять предмет в руку (из хотбара или рюкзака; хотбар полон — обмен с первой ячейкой).
async fn hold(bot: &Client, kind: ItemKind) -> Result<(), String> {
    if bot.get_held_item().is_ok_and(|s| !s.is_empty() && s.kind() == kind) {
        return Ok(());
    }
    let have = bot
        .get_inventory()
        .ok()
        .map(|inv| count_item_in_inventory(&inv, kind))
        .unwrap_or(0);
    if have == 0 {
        return Err(format!("нет в инвентаре: {}", kind.to_str().trim_start_matches("minecraft:")));
    }
    if crate::azalea::force_hold_in_hotbar(bot, kind).await.is_ok() {
        return Ok(());
    }
    let inv = bot.get_inventory().map_err(|e| format!("инвентарь: {e:?}"))?;
    let menu = inv.menu().ok().flatten().ok_or("инвентарь: нет меню")?;
    let hb = *menu.hotbar_slots_range().start();
    let src = find_item_slot_in_main_inventory(&inv, kind).ok_or("предмет не найден в рюкзаке")?;
    inv.left_click(src);
    sleep(Duration::from_millis(150)).await;
    drop(inv);
    let inv = bot.get_inventory().map_err(|e| format!("инвентарь: {e:?}"))?;
    inv.left_click(hb);
    sleep(Duration::from_millis(150)).await;
    drop(inv);
    let inv = bot.get_inventory().map_err(|e| format!("инвентарь: {e:?}"))?;
    inv.left_click(src);
    sleep(Duration::from_millis(200)).await;
    drop(inv);
    bot.set_selected_hotbar_slot(0);
    if crate::azalea::wait_for_held_item(bot, kind, 1500).await {
        Ok(())
    } else {
        Err(format!("не взял в руку {}", kind.to_str()))
    }
}

fn chunks(bot: &Client) -> Option<azalea_world::ChunkStorage> {
    Some(bot.world().ok()?.read().chunks.clone())
}

async fn goto_goal(bot: &Client, goal: impl azalea::pathfinder::goals::Goal + 'static, secs: u64) {
    let fut = bot.goto_with_opts(goal, PathfinderOpts::new().allow_mining(false));
    if tokio::time::timeout(Duration::from_secs(secs), fut).await.is_err() {
        bot.force_stop_pathfinding();
    }
    sleep(Duration::from_millis(250)).await; // остановиться
}

/// Сломать блок ровно в `pos` (подойти, кирка для твёрдого). true — клетка стала свободной.
pub async fn mine_cell(bot: &Client, pos: BlockPos) -> bool {
    let free = |bot: &Client| is_free_name(&name_of(state_at(bot, pos)));
    if free(bot) {
        return true;
    }
    let eye_far = bot
        .position()
        .map(|p| {
            let c = pos.center();
            ((p.x - c.x).powi(2) + (p.y + 1.62 - c.y).powi(2) + (p.z - c.z).powi(2)).sqrt() > 4.2
        })
        .unwrap_or(true);
    if eye_far && let Some(ch) = chunks(bot) {
        goto_goal(bot, ReachBlockPosGoal::new(pos, ch), 8).await;
    }
    if let Some(st) = state_at(bot, pos)
        && crate::azalea::inventory::is_hard_block(st)
    {
        let _ = crate::azalea::inventory::auto_equip_best_pickaxe(bot).await;
    }
    bot.look_at(pos.center());
    sleep(Duration::from_millis(100)).await;
    for i in 0..60 {
        if free(bot) {
            return true;
        }
        if i % 5 == 0 && !bot.is_mining() {
            bot.start_mining(pos);
        }
        sleep(Duration::from_millis(200)).await;
    }
    free(bot)
}

/// Горючее рядом с клеткой (лава поджигает): первое найденное.
pub fn flammable_near(bot: &Client, pos: BlockPos, r: i32) -> Option<(BlockPos, String)> {
    for dx in -r..=r {
        for dy in -1..=r {
            for dz in -r..=r {
                let p = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                let n = name_of(state_at(bot, p));
                let burns = n.ends_with("_log") || n.ends_with("_planks") || n.ends_with("_leaves")
                    || n.ends_with("_wood") || n.ends_with("_wool") || n.ends_with("_fence")
                    || n.ends_with("_stairs") && n.contains("oak")
                    || matches!(n.as_str(), "hay_block" | "bookshelf" | "tnt" | "coal_block" | "crafting_table" | "chest" | "barrel");
                if burns {
                    return Some((p, n));
                }
            }
        }
    }
    None
}

/// Поставить `item` ровно в `pos` (item "air" — сломать то, что там стоит). `avoid` — клетки,
/// где нельзя стоять (ещё не построенная схема). Ok — короткий отчёт, Err — причина.
pub async fn place_exact(
    bot: &Client,
    item: &str,
    pos: BlockPos,
    avoid: HashSet<BlockPos>,
) -> Result<String, String> {
    let at = |p: BlockPos| format!("({},{},{})", p.x, p.y, p.z);
    let item_n = normalize_item(item);
    let item_n = item_n.trim_start_matches("minecraft:").to_string();
    if item_n == "air" {
        return if mine_cell(bot, pos).await {
            Ok(format!("убрал блок в {}", at(pos)))
        } else {
            Err(format!("не сломал {} в {}", name_of(state_at(bot, pos)), at(pos)))
        };
    }
    let fluid = fluid_of(&item_n);
    let use_kind = match fluid {
        Some(BlockKind::Water) => ItemKind::WaterBucket,
        Some(_) => ItemKind::LavaBucket,
        None => ItemKind::from_str(&item_n).map_err(|_| format!("неизвестный предмет {item}"))?,
    };
    let want_block = match fluid {
        Some(f) => Some(f),
        None => item_to_block_kind(&item_n),
    };
    if cell_matches(state_at(bot, pos), &item_n) {
        return Ok(format!("{item_n} уже стоит в {}", at(pos)));
    }
    // agent_npc: бот стоит в этой клетке (ногами или головой) — сначала шагнуть в соседнюю свободную,
    // не в постройку; не вышло — сразу вернуть ход модели, а не ждать впустую.
    let occupied = |bot: &Client| {
        bot.position().ok().is_some_and(|p| {
            let (bx, by, bz) = (p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
            bx == pos.x && bz == pos.z && (by == pos.y || by + 1 == pos.y)
        })
    };
    if occupied(bot) {
        if let Ok(p) = bot.position() {
            let feet = BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (-1, -1), (1, -1), (-1, 1)] {
                let c = BlockPos::new(feet.x + dx, feet.y, feet.z + dz);
                if avoid.contains(&c) || avoid.contains(&c.up(1)) {
                    continue;
                }
                let free = |q: BlockPos| state_at(bot, q).is_none_or(|s| air_like(s) || is_free_name(&name_of(Some(s))));
                if free(c) && free(c.up(1)) {
                    goto_goal(bot, azalea::pathfinder::goals::BlockPosGoal(c), 3).await;
                    if !occupied(bot) {
                        break;
                    }
                }
            }
        }
        if occupied(bot) {
            return Err(format!("в клетке {} стоишь ты сам, и рядом некуда шагнуть — отойди или сдвинь постройку", at(pos)));
        }
    }
    if bot.get_inventory().ok().map(|inv| count_item_in_inventory(&inv, use_kind)).unwrap_or(0) == 0 {
        return Err(format!("нет в инвентаре: {}", use_kind.to_str().trim_start_matches("minecraft:")));
    }
    // 1. клетка: трава/снег — сломать (луч к опоре цепляется за их контур); чужой блок — отказ
    let now = name_of(state_at(bot, pos));
    if is_replaceable_name(&now) && !is_fluid_name(&now) {
        if !mine_cell(bot, pos).await {
            return Err(format!("не расчистил {now} в {}", at(pos)));
        }
    } else if !is_free_name(&now) {
        return Err(format!("клетка {} занята: {now}", at(pos)));
    }
    if fluid == Some(BlockKind::Lava)
        && let Some((p, n)) = flammable_near(bot, pos, 2)
    {
        return Err(format!("рядом с лавой горючее: {n} в {}", at(p)));
    }
    // 2. опоры и где стоять
    let faces = support_faces(bot, pos);
    if faces.is_empty() {
        return Err(format!("нет опоры у {}", at(pos)));
    }
    let ch = chunks(bot).ok_or("мир не загружен")?;
    let mut avoid = avoid;
    avoid.remove(&pos);
    // Узел пути считает глаза над центром клетки, а бот может стоять не в центре: если с
    // настоящих глаз грани не видно — эту клетку тоже в запрет и идти дальше (до 3 раз).
    let real_eye = |bot: &Client| {
        bot.position().ok().map(|p| azalea::Vec3::new(p.x, p.y + 1.62, p.z))
    };
    let mut seen = None;
    for round in 0..3 {
        let goal = PlaceGoal::new(pos, faces.clone(), avoid.clone(), ch.clone());
        if let Some(eye) = real_eye(bot)
            && !body_hits(bot, pos)
            && feet(bot).is_some_and(|f| !avoid.contains(&f) && !avoid.contains(&f.up(1)))
            && let Some(v) = goal.visible_from(eye)
        {
            seen = Some(v);
            break;
        }
        if round > 0 && let Some(f) = feet(bot) {
            avoid.insert(f);
        }
        let start = feet(bot);
        let goal = PlaceGoal::new(pos, faces.clone(), avoid.clone(), ch.clone());
        // недостижимо — не ждать долго: 8 с, потом по 5 с (в сумме меньше тайм-аута команды)
        goto_goal(bot, goal, if round == 0 { 8 } else { 5 }).await;
        eprintln!(
            "[place_exact] {item_n} {} round={round} faces={} avoid={} start={start:?} now={:?}",
            at(pos),
            faces.len(),
            avoid.len(),
            bot.position().ok()
        );
    }
    if body_hits(bot, pos) {
        return Err(format!("стою в клетке {}", at(pos)));
    }
    let Some((support, face, hit)) = seen else {
        return Err(format!("не видно ни одной грани опоры у {} (не дошёл)", at(pos)));
    };
    // 4. в руку, взгляд, клик
    hold(bot, use_kind).await?;
    bot.look_at(hit);
    sleep(Duration::from_millis(150)).await;
    match fluid {
        Some(_) => bot.use_item_air(),
        None => bot.block_interact_face(support, face, hit),
    }
    // 5. проверка
    for _ in 0..25 {
        sleep(Duration::from_millis(100)).await;
        let st = state_at(bot, pos);
        let ok = match (fluid, want_block) {
            (Some(f), _) => is_source(st, f),
            (None, Some(k)) => st.is_some_and(|s| BlockKind::from(s) == k),
            (None, None) => cell_matches(st, &item_n),
        };
        if ok {
            return Ok(format!("поставил {item_n} в {}", at(pos)));
        }
    }
    Err(format!(
        "клик по {} грань {:?} — в {} теперь {}",
        at(support),
        face,
        at(pos),
        name_of(state_at(bot, pos))
    ))
}

/// Состояние стройки по схеме: для каждой клетки — ok / free / wrong, есть ли опора, куда
/// ставить временную опору; плюс где бот и чем подпирать.
pub fn build_state(bot: &Client, blocks: &[(BlockPos, String)]) -> String {
    let targets: HashSet<BlockPos> = blocks.iter().map(|(p, _)| *p).collect();
    let mut cells = Vec::new();
    let mut need: std::collections::BTreeMap<String, u32> = Default::default();
    for (i, (p, b)) in blocks.iter().enumerate() {
        let st = state_at(bot, *p);
        let now = name_of(st);
        let ok = cell_matches(st, b);
        let free = !ok && is_free_name(&now);
        if !ok {
            *need.entry(normalize_item(b)).or_default() += 1;
        }
        let sup = !support_faces(bot, *p).is_empty();
        let mut temp = serde_json::Value::Null;
        if free && !sup {
            // столбик вниз: первая свободная клетка, у которой снизу опора
            let mut c = p.down(1);
            for _ in 0..6 {
                if targets.contains(&c) || !is_free_name(&name_of(state_at(bot, c))) {
                    break;
                }
                if is_support_state(state_at(bot, c.down(1))) {
                    temp = serde_json::json!([c.x, c.y, c.z]);
                    break;
                }
                c = c.down(1);
            }
        }
        cells.push(serde_json::json!({
            "i": i, "st": if ok { "ok" } else if free { "free" } else { "wrong" },
            "now": now, "sup": sup, "temp": temp,
        }));
    }
    let mut filler = serde_json::Value::Null;
    if let Ok(inv) = bot.get_inventory() {
        for cand in ["dirt", "cobblestone", "cobbled_deepslate", "netherrack", "oak_planks", "birch_planks", "spruce_planks"] {
            if let Ok(k) = ItemKind::from_str(cand)
                && count_item_in_inventory(&inv, k) > need.get(cand).copied().unwrap_or(0)
            {
                filler = serde_json::Value::String(cand.to_string());
                break;
            }
        }
    }
    let f = feet(bot).map(|f| serde_json::json!([f.x, f.y, f.z])).unwrap_or_default();
    serde_json::json!({ "bot": f, "filler": filler, "cells": cells }).to_string()
}

/// Ближайший источник жидкости `kind` в радиусе r (по горизонтали; ±8 по высоте).
fn find_source(bot: &Client, kind: BlockKind, r: i32, skip: &HashSet<BlockPos>) -> Vec<BlockPos> {
    let Some(me) = feet(bot) else { return vec![] };
    let Ok(world) = bot.world() else { return vec![] };
    let w = world.read();
    let mut found = Vec::new();
    for dx in -r..=r {
        for dz in -r..=r {
            for dy in -8..=8 {
                let p = BlockPos::new(me.x + dx, me.y + dy, me.z + dz);
                if skip.contains(&p) {
                    continue;
                }
                // источник, к которому есть воздух сверху или сбоку (в толще камня не достать;
                // лава в пещере под навесом — достаётся сбоку)
                // agent_npc: в пещерах воздух — cave_air, а BlockState::is_air() узнаёт только air
                let open = |q: BlockPos| w.get_block_state(q).is_some_and(air_like);
                if is_source(w.get_block_state(p), kind)
                    && (open(p.up(1))
                        || open(p.north(1))
                        || open(p.south(1))
                        || open(p.east(1))
                        || open(p.west(1)))
                {
                    found.push(p);
                }
            }
        }
    }
    // ближние и на нашей высоте — первыми
    found.sort_by_key(|p| p.distance_squared_to(me) + 4 * (p.y - me.y).pow(2));
    found
}

/// Воздух любого вида: air, cave_air, void_air (`BlockState::is_air` узнаёт только air).
fn air_like(s: azalea::block::BlockState) -> bool {
    s.is_air() || matches!(BlockKind::from(s), BlockKind::CaveAir | BlockKind::VoidAir)
}

/// agent_npc: источники без воздуха рядом (в толще камня), ближние первыми.
fn closed_sources(bot: &Client, kind: BlockKind, r: i32) -> Vec<BlockPos> {
    let Ok(me) = bot.position().map(|p| BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32)) else {
        return vec![];
    };
    let Ok(world) = bot.world() else { return vec![] };
    let w = world.read();
    let mut found = Vec::new();
    for dx in -r..=r {
        for dz in -r..=r {
            for dy in -8..=8 {
                let p = BlockPos::new(me.x + dx, me.y + dy, me.z + dz);
                if is_source(w.get_block_state(p), kind) {
                    found.push(p);
                }
            }
        }
    }
    found.sort_by_key(|p| p.distance_squared_to(me));
    found
}

/// Наполнить пустое ведро из источника (`pos`, иначе ближайший в радиусе 32). Ok — где взял.
pub async fn fill_bucket(bot: &Client, fluid: &str, pos: Option<BlockPos>) -> Result<String, String> {
    let kind = fluid_of(fluid).ok_or_else(|| format!("жидкость {fluid}? нужна water или lava"))?;
    let full = if kind == BlockKind::Water { ItemKind::WaterBucket } else { ItemKind::LavaBucket };
    let count = |bot: &Client, k: ItemKind| {
        bot.get_inventory().ok().map(|inv| count_item_in_inventory(&inv, k)).unwrap_or(0)
    };
    if count(bot, ItemKind::Bucket) == 0 {
        return Err("нет пустого ведра (bucket)".into());
    }
    let sources = match pos {
        Some(p) => vec![p],
        None => find_source(bot, kind, 32, &HashSet::new()),
    };
    if sources.is_empty() {
        // agent_npc: честно — есть ли источники, закрытые со всех сторон (до них надо докопаться)
        let closed = closed_sources(bot, kind, 32);
        if closed.is_empty() {
            return Err(format!("в радиусе 32 нет ни одного источника {fluid}"));
        }
        let list: Vec<String> = closed.iter().take(4).map(|p| format!("({},{},{})", p.x, p.y, p.z)).collect();
        return Err(format!(
            "открытых источников {fluid} нет, но есть закрытые со всех сторон блоками: {} — \
             сломай блок рядом с источником (сверху или сбоку), чтобы к нему был воздух, и набери снова",
            list.join(", ")
        ));
    }
    let before = count(bot, full);
    let mut last = String::new();
    // agent_npc: сначала — любой источник, видный с того места, где стоим (не ходить зря)
    let start = bot.position().ok();
    let visible_now = chunks(bot).and_then(|ch| {
        let p = bot.position().ok()?;
        let eye = azalea::Vec3::new(p.x, p.y + 1.62, p.z);
        sources.iter().copied().find(|s| azalea::pathfinder::goals::fluid_hit(eye, *s, 4.5, &ch))
    });
    let mut sources = sources;
    if let Some(v) = visible_now {
        sources.retain(|s| *s != v);
        sources.insert(0, v);
    }
    for src in sources.into_iter().take(3) {
        let at = format!("({},{},{})", src.x, src.y, src.z);
        let ch = chunks(bot).ok_or("мир не загружен")?;
        let eye_ok = |bot: &Client, ch: &azalea_world::ChunkStorage| {
            bot.position()
                .map(|p| azalea::pathfinder::goals::fluid_hit(azalea::Vec3::new(p.x, p.y + 1.62, p.z), src, 4.5, ch))
                .unwrap_or(false)
        };
        if !eye_ok(bot, &ch) {
            goto_goal(bot, FluidReachGoal { pos: src, reach: 4.5, chunk_storage: ch.clone() }, 10).await;
        }
        if !eye_ok(bot, &ch) {
            last = format!("не подошёл к источнику {at} (не нашёл места, откуда он виден)");
            // не бродить: если ушёл дальше 6 блоков от места старта — вернуться
            if let (Some(st), Ok(now)) = (start, bot.position()) {
                let far = (st.x - now.x).powi(2) + (st.z - now.z).powi(2) > 36.0;
                if far {
                    let back = BlockPos::new(st.x.floor() as i32, st.y.floor() as i32, st.z.floor() as i32);
                    goto_goal(bot, azalea::pathfinder::goals::BlockPosGoal(back), 15).await;
                }
            }
            continue;
        }
        hold(bot, ItemKind::Bucket).await?;
        bot.look_at(src.center());
        sleep(Duration::from_millis(150)).await;
        bot.use_item_air();
        for _ in 0..20 {
            sleep(Duration::from_millis(100)).await;
            if count(bot, full) > before {
                return Ok(format!("набрал {} из {at}", full.to_str().trim_start_matches("minecraft:")));
            }
        }
        last = format!("ведро не наполнилось у {at}");
    }
    Err(last)
}

/// Отлить обсидиан в клетку `t`: лава в t, вода уровнем выше рядом, воду собрать обратно.
pub async fn cast_obsidian(bot: &Client, t: BlockPos) -> Result<String, String> {
    let at = |p: BlockPos| format!("({},{},{})", p.x, p.y, p.z);
    if name_of(state_at(bot, t)) == "obsidian" {
        return Ok(format!("в {} уже обсидиан", at(t)));
    }
    let count = |bot: &Client, k: ItemKind| {
        bot.get_inventory().ok().map(|inv| count_item_in_inventory(&inv, k)).unwrap_or(0)
    };
    let mut miss = Vec::new();
    if count(bot, ItemKind::LavaBucket) == 0 && !is_source(state_at(bot, t), BlockKind::Lava) {
        miss.push("lava_bucket");
    }
    if count(bot, ItemKind::WaterBucket) == 0 {
        miss.push("water_bucket");
    }
    if !miss.is_empty() {
        return Err(format!("не хватает: {}", miss.join(", ")));
    }
    // дно и стенки — твёрдые, иначе лава растечётся
    let walls: Vec<BlockPos> = [Direction::Down, Direction::North, Direction::South, Direction::West, Direction::East]
        .into_iter()
        .map(|d| t.offset_with_direction(d))
        .filter(|p| !is_support_state(state_at(bot, *p)))
        .collect();
    if !walls.is_empty() {
        let l: Vec<String> = walls.iter().map(|p| at(*p)).collect();
        return Err(format!("у {} нет твёрдых дна/стенок: {}", at(t), l.join(" ")));
    }
    let up = t.up(1);
    if !is_free_name(&name_of(state_at(bot, up))) {
        return Err(format!("над {} занято: {}", at(t), name_of(state_at(bot, up))));
    }
    // W — сосед клетки над t, свободный, со стенкой t под собой
    let w = Direction::HORIZONTAL
        .into_iter()
        .map(|d| up.offset_with_direction(d))
        .find(|p| name_of(state_at(bot, *p)) == "air" && is_support_state(state_at(bot, p.down(1))))
        .ok_or_else(|| format!("рядом над {} нет места для воды", at(t)))?;
    let mut avoid: HashSet<BlockPos> = [t, up, w].into_iter().collect();
    // бот не ниже уровня лавы: клетки ниже t тоже запретны рядом
    for dx in -3..=3 {
        for dz in -3..=3 {
            avoid.insert(BlockPos::new(t.x + dx, t.y - 1, t.z + dz));
        }
    }
    if !is_source(state_at(bot, t), BlockKind::Lava) {
        place_exact(bot, "lava", t, avoid.clone()).await.map_err(|e| format!("лава: {e}"))?;
    }
    place_exact(bot, "water", w, avoid.clone()).await.map_err(|e| format!("вода: {e}"))?;
    let mut done = false;
    for _ in 0..40 {
        sleep(Duration::from_millis(100)).await;
        if name_of(state_at(bot, t)) == "obsidian" {
            done = true;
            break;
        }
    }
    // собрать воду обратно
    let back = fill_bucket(bot, "water", Some(w)).await;
    let now = name_of(state_at(bot, t));
    if done || now == "obsidian" {
        Ok(format!(
            "обсидиан в {}{}",
            at(t),
            match back {
                Ok(_) => String::new(),
                Err(e) => format!("; воду из {} не собрал: {e}", at(w)),
            }
        ))
    } else {
        Err(format!("в {} не обсидиан, а {now}", at(t)))
    }
}
