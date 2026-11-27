//! 放置工具：place / build / build_blueprint / list_blueprints（P3.2 按域拆分，tools_azalea 域模块）。
use super::*;

/// 放置方块（把手持物品放到坐标旁）。
pub struct PlaceTool {
    ctx: Arc<AzaleaToolCtx>,
}
impl PlaceTool {
    pub fn new(ctx: Arc<AzaleaToolCtx>) -> Self {
        Self { ctx }
    }
}
impl GameTool for PlaceTool {
    fn name(&self) -> &str {
        "place"
    }
    fn description(&self) -> &str {
        "把手持物品 item 放置到世界坐标 (x,y,z) 旁（右键放置）。\n\
         需背包持有该物品；常用于放置工作台/熔炉以便后续 craft_3x3 / smelt。\n\
         item 为目标物品 id（如 \"crafting_table\"），坐标用整数。"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "item": { "type": "string", "description": "物品 id，如 crafting_table / furnace" },
                "x": { "type": "integer" },
                "y": { "type": "integer" },
                "z": { "type": "integer" }
            },
            "required": ["item", "x", "y", "z"]
        })
    }
    fn effects(&self) -> ToolEffects {
        ToolEffects::write()
    }
    fn execute(
        &self,
        _call_id: &str,
        args: Value,
        _on_update: Option<craft_agent::core::tool::ToolUpdateFn>,
    ) -> anyhow::Result<ToolResult> {
        let item = args
            .get("item")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("缺少 item"))?
            .to_string();
        let x = args
            .get("x")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow::anyhow!("缺少 x"))? as i32;
        let y = args
            .get("y")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow::anyhow!("缺少 y"))? as i32;
        let z = args
            .get("z")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow::anyhow!("缺少 z"))? as i32;
        let r = self
            .ctx
            .adapter
            .execute_shared(Action::Minecraft(MinecraftAction::Place {
                item: item.clone(),
                x,
                y,
                z,
            }))?;
        // 行动回写：仅当放置成功时才回写世界记忆。
        // P5 修复：原代码无条件 record，导致 do_place 失败后 LLM 仍能在记忆中看到
        // 「已放置 crafting_table」，下一轮 perceive 又因实际方块不存在而遗忘——
        // 这种"先记后忘"会让 LLM 困惑（记忆与感知矛盾）。
        if r.ok {
            let pos = MemoryPos::new(x, y, z);
            let kind = match item.as_str() {
                "chest" | "barrel" | "shulker_box" => MemoryKind::Container,
                "lava" | "water" | "fire" => MemoryKind::Hazard,
                "nether_portal" | "end_portal" => MemoryKind::Portal,
                _ => MemoryKind::Structure,
            };
            self.ctx
                .memory
                .record(pos, kind, Some(&item), &item.clone(), None);
        }
        Ok(ToolResult {
            message: r.detail,
            is_error: !r.ok,
            images: vec![],
        })
    }
}

/// 执行蓝图建造：按 JSON 描述的方块列表依次放置。
/// 格式: {"blocks":[{"x":10,"y":64,"z":20,"block":"oak_planks"}, ...]}
/// 自动检查背包是否有材料，缺材料时报错。每步先 goto 到目标位置再 place。
pub struct BuildTool {
    ctx: Arc<AzaleaToolCtx>,
}
impl BuildTool {
    pub fn new(ctx: Arc<AzaleaToolCtx>) -> Self {
        Self { ctx }
    }
}
impl GameTool for BuildTool {
    fn name(&self) -> &str {
        "build"
    }
    fn description(&self) -> &str {
        "按蓝图建造：JSON 格式 {\"blocks\":[{\"x\":10,\"y\":64,\"z\":20,\"block\":\"oak_planks\"}, ...]}。\
         block 可为 \"water\"/\"lava\"（источник, ставится ведром, последними）。\
         Сам ломает неверные блоки, ставит снизу вверх, временные опоры убирает; seconds — лимит времени (300).\
         例: build(blueprint=\"{\\\"blocks\\\":[{\\\"x\\\":10,\\\"y\\\":64,\\\"z\\\":20,\\\"block\\\":\\\"oak_planks\\\"}]}\")"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "blueprint": { "type": "string", "description": "JSON 蓝图，格式 {\"blocks\":[{\"x\":int,\"y\":int,\"z\":int,\"block\":\"id\"}]}" },
                "seconds": { "type": "integer", "description": "лимит времени, с (по умолчанию 300)" }
            },
            "required": ["blueprint"]
        })
    }
    fn effects(&self) -> ToolEffects {
        ToolEffects::write()
    }
    fn execute(
        &self,
        _call_id: &str,
        args: Value,
        _on_update: Option<craft_agent::core::tool::ToolUpdateFn>,
    ) -> anyhow::Result<ToolResult> {
        let bp_str = args
            .get("blueprint")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("缺少 blueprint"))?;
        let limit_s = args.get("seconds").and_then(|v| v.as_u64()).unwrap_or(300).clamp(30, 900);
        let adapter = self.ctx.adapter.0.clone();
        let (message, is_error) = build_loop(&adapter, bp_str, limit_s)?;
        Ok(ToolResult { message, is_error, images: vec![] })
    }
}


/// Клетка схемы.
struct Cell {
    p: (i32, i32, i32),
    block: String,
    /// 0 — твёрдый, 1 — вода, 2 — лава (ставятся последними, лава — самой последней)
    class: u8,
}

/// agent_npc: цикл стройки. После каждого шага заново читает мир (BuildState): ломает
/// неверные блоки, ставит ближайшую готовую клетку (есть опора, под ней нет недостроенного),
/// при тупике — временная опора столбиком вниз; ≤3 попыток на клетку, общий лимит времени;
/// в конце убирает опоры. Идеи: Baritone BuilderProcess (только идеи), mineflayer-builder.
fn build_loop(
    adapter: &Arc<Mutex<MinecraftAzaleaAdapter>>,
    bp_str: &str,
    limit_s: u64,
) -> anyhow::Result<(String, bool)> {
    use std::collections::{HashMap, HashSet};
    let bp: serde_json::Value =
        serde_json::from_str(bp_str).map_err(|e| anyhow::anyhow!("JSON 解析失败: {e}"))?;
    let raw = bp
        .get("blocks")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("缺少 blocks 数组"))?;
    let mut cells: Vec<Cell> = Vec::new();
    let mut seen = HashSet::new();
    for b in raw {
        let g = |k: &str| b.get(k).and_then(|n| n.as_i64()).map(|n| n as i32);
        let (Some(x), Some(y), Some(z)) = (g("x"), g("y"), g("z")) else { continue };
        let block = b.get("block").and_then(|v| v.as_str()).unwrap_or("").trim_start_matches("minecraft:").to_string();
        if block.is_empty() || !seen.insert((x, y, z)) {
            continue;
        }
        let class = match block.as_str() {
            "water" | "water_bucket" => 1,
            "lava" | "lava_bucket" => 2,
            _ => 0,
        };
        cells.push(Cell { p: (x, y, z), block, class });
    }
    if cells.is_empty() {
        anyhow::bail!("blocks пуст");
    }
    let blocks_json = serde_json::json!({
        "blocks": cells.iter().map(|c| serde_json::json!({"x": c.p.0, "y": c.p.1, "z": c.p.2, "block": c.block})).collect::<Vec<_>>()
    })
    .to_string();
    // предпросмотр: материалы (неверные блоки ломаем сами — «занято» не повод отказать)
    let plan_raw = _exec_action(adapter, MinecraftAction::PlanBuild { blocks: blocks_json.clone() });
    if let Some(plan) = plan_raw.find('{').and_then(|i| serde_json::from_str::<Value>(&plan_raw[i..]).ok()) {
        let missing = plan.get("missing").and_then(|v| v.as_object()).cloned().unwrap_or_default();
        let errs: Vec<String> = plan
            .get("errors")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|e| e.as_str().map(String::from))
            .filter(|e| e.starts_with("неизвестный"))
            .collect();
        if !missing.is_empty() || !errs.is_empty() {
            let miss: Vec<String> = missing.iter().map(|(k, v)| format!("{k} ×{v}")).collect();
            return Ok((
                format!(
                    "Не строю, ничего не поставлено.{}{}",
                    if miss.is_empty() { String::new() } else { format!(" Не хватает: {}.", miss.join(", ")) },
                    if errs.is_empty() { String::new() } else { format!(" Проблемы: {}.", errs.join("; ")) }
                ),
                true,
            ));
        }
    }
    let read_state = || -> Option<Value> {
        let r = _exec_action(adapter, MinecraftAction::BuildState { blocks: blocks_json.clone() });
        r.find('{').and_then(|i| serde_json::from_str::<Value>(&r[i..]).ok())
    };
    let place = |item: &str, p: (i32, i32, i32), avoid: Vec<(i32, i32, i32)>| -> Result<(), String> {
        let r = _exec_action(
            adapter,
            MinecraftAction::PlaceExact { item: item.to_string(), x: p.0, y: p.1, z: p.2, avoid },
        );
        if r.starts_with("Готово") { Ok(()) } else { Err(r.trim_start_matches("Ошибка: ").to_string()) }
    };
    let xyz = |v: &Value| -> Option<(i32, i32, i32)> {
        let a = v.as_array()?;
        Some((a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32, a.get(2)?.as_i64()? as i32))
    };
    let d2 = |a: (i32, i32, i32), b: (i32, i32, i32)| {
        (a.0 - b.0).pow(2) + (a.1 - b.1).pow(2) + (a.2 - b.2).pow(2)
    };
    let started = std::time::Instant::now();
    let mut fails: HashMap<usize, (u32, String)> = HashMap::new();
    let mut temps: Vec<(i32, i32, i32)> = Vec::new();
    let mut already = 0usize;
    let mut first = true;
    let mut stop_reason = String::new();
    let mut steps = 0u32;
    loop {
        if started.elapsed().as_secs() > limit_s {
            stop_reason = format!("вышло время ({limit_s} с)");
            break;
        }
        steps += 1;
        if steps > 40 + 6 * cells.len() as u32 {
            stop_reason = "слишком много шагов".into();
            break;
        }
        let Some(st) = read_state() else {
            stop_reason = "не прочитал мир".into();
            break;
        };
        let me = st.get("bot").and_then(xyz).unwrap_or((0, 0, 0));
        let filler = st.get("filler").and_then(|v| v.as_str()).map(String::from);
        let sts: Vec<Value> = st.get("cells").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let status = |i: usize| sts.get(i).and_then(|c| c["st"].as_str()).unwrap_or("?").to_string();
        if first {
            already = (0..cells.len()).filter(|&i| status(i) == "ok").count();
            first = false;
        }
        let todo: Vec<usize> = (0..cells.len()).filter(|&i| status(i) != "ok").collect();
        if todo.is_empty() {
            break;
        }
        let todo_pos: HashSet<(i32, i32, i32)> = todo.iter().map(|&i| cells[i].p).collect();
        // где нельзя стоять: недостроенные клетки и путь будущей жидкости (рядом с ней и ниже)
        let mut avoid_set = todo_pos.clone();
        for &i in todo.iter().filter(|&&i| cells[i].class > 0) {
            let (x, y, z) = cells[i].p;
            for dx in -1..=1 {
                for dz in -1..=1 {
                    for dy in -1..=0 {
                        avoid_set.insert((x + dx, y + dy, z + dz));
                    }
                }
            }
        }
        let avoid: Vec<(i32, i32, i32)> = avoid_set.into_iter().collect();
        let alive = |i: &usize| fails.get(i).map_or(true, |f| f.0 < 3);
        let fail = |i: usize, why: String, fails: &mut HashMap<usize, (u32, String)>| {
            let e = fails.entry(i).or_insert((0, String::new()));
            e.0 += if why.starts_with("нет в инвентаре") { 3 } else { 1 };
            e.1 = why;
        };
        // 1. неверный блок — сломать (под ногами — в последнюю очередь)
        let under = (me.0, me.1 - 1, me.2);
        if let Some(&i) = todo
            .iter()
            .filter(|i| alive(i) && status(**i) == "wrong")
            .min_by_key(|&&i| (cells[i].p == under, d2(cells[i].p, me)))
        {
            if let Err(e) = place("air", cells[i].p, vec![]) {
                fail(i, format!("не сломал старый блок: {e}"), &mut fails);
            }
            continue;
        }
        // 2. готовая клетка: свободна, есть опора, под ней нет недостроенного
        let solids_left = todo.iter().any(|&i| cells[i].class == 0);
        let ready = |i: &usize| {
            let c = &cells[*i];
            let s = &sts[*i];
            alive(i)
                && s["st"] == "free"
                && s["sup"] == true
                && !todo_pos.contains(&(c.p.0, c.p.1 - 1, c.p.2))
                && (c.class == 0 || !solids_left)
        };
        if let Some(&i) = todo
            .iter()
            .filter(|i| ready(i))
            .min_by_key(|&&i| (cells[i].class, cells[i].p.1, d2(cells[i].p, me)))
        {
            if let Err(e) = place(&cells[i].block, cells[i].p, avoid.clone()) {
                // agent_npc: «стоишь ты сам» — сразу вернуть ход модели, а не повторять
                if e.contains("стоишь ты сам") {
                    fail(i, e.clone(), &mut fails);
                    stop_reason = e;
                    break;
                }
                fail(i, e, &mut fails);
            }
            continue;
        }
        // 3. тупик: временная опора под нижней клеткой без опоры
        if let Some(&i) = todo
            .iter()
            .filter(|i| alive(i) && cells[**i].class == 0 && sts[**i]["st"] == "free" && sts[**i]["sup"] == false)
            .min_by_key(|&&i| (cells[i].p.1, d2(cells[i].p, me)))
        {
            match (sts[i].get("temp").and_then(xyz), &filler) {
                (Some(t), Some(f)) => match place(f, t, avoid.clone()) {
                    Ok(()) => temps.push(t),
                    Err(e) => fail(i, format!("временная опора в ({},{},{}): {e}", t.0, t.1, t.2), &mut fails),
                },
                (None, _) => {
                    fail(i, "нет опоры, и столбик до земли не поставить (глубже 6)".into(), &mut fails);
                    fails.get_mut(&i).unwrap().0 = 3;
                }
                (_, None) => {
                    fail(i, "нет опоры, а подпереть нечем (земля/булыжник/доски)".into(), &mut fails);
                    fails.get_mut(&i).unwrap().0 = 3;
                }
            }
            continue;
        }
        // ничего больше не сделать
        if todo.iter().any(|i| alive(i)) && todo.iter().any(|&i| cells[i].class > 0) && solids_left {
            for &i in todo.iter().filter(|&&i| cells[i].class > 0) {
                fails.entry(i).or_insert((3, "жидкость не лью: рамка не достроена".into()));
            }
        }
        break;
    }
    // временные опоры — сверху вниз
    let mut temps_left = 0;
    if !temps.is_empty() {
        let mut t = temps.clone();
        t.sort_by_key(|p| -p.1);
        for p in t {
            if place("air", p, vec![]).is_err() {
                temps_left += 1;
            }
        }
        let _ = _exec_action(adapter, MinecraftAction::Pickup);
    }
    // итог по факту
    let st = read_state();
    let sts: Vec<Value> = st
        .as_ref()
        .and_then(|s| s.get("cells").and_then(|v| v.as_array()).cloned())
        .unwrap_or_default();
    let not_ok: Vec<usize> = (0..cells.len())
        .filter(|&i| sts.get(i).and_then(|c| c["st"].as_str()) != Some("ok"))
        .collect();
    let n = cells.len();
    let ok_n = n - not_ok.len();
    let mut out = format!("Стройка: на месте {ok_n} из {n}");
    if already > 0 {
        out.push_str(&format!(" (уже стояло {already})"));
    }
    out.push('.');
    if !not_ok.is_empty() {
        out.push_str(&format!(" Не поставлено {}:", not_ok.len()));
        for &i in not_ok.iter().take(10) {
            let c = &cells[i];
            let why = fails
                .get(&i)
                .map(|f| f.1.clone())
                .unwrap_or_else(|| {
                    if stop_reason.is_empty() { "не дошла очередь".into() } else { stop_reason.clone() }
                });
            let why: String = why.chars().take(140).collect();
            out.push_str(&format!("\n- {} ({},{},{}): {why}", c.block, c.p.0, c.p.1, c.p.2));
        }
        if not_ok.len() > 10 {
            out.push_str(&format!("\n- и ещё {}", not_ok.len() - 10));
        }
    }
    if !temps.is_empty() {
        out.push_str(&format!(
            "\nВременных опор: {}, {}.",
            temps.len(),
            if temps_left == 0 { "убраны".to_string() } else { format!("не убрано {temps_left}") }
        ));
    }
    Ok((out, !not_ok.is_empty()))
}

/// 按预定义蓝图名称建造（P2-1）。
/// 蓝图存放在 `blueprints/` 目录，bot 调用 `build_blueprint(name, x, y, z)` 即可
/// 在原点 (x,y,z) 实例化蓝图（相对坐标→绝对坐标自动展开）。
pub struct BuildBlueprintTool {
    ctx: Arc<AzaleaToolCtx>,
}
impl BuildBlueprintTool {
    pub fn new(ctx: Arc<AzaleaToolCtx>) -> Self {
        Self { ctx }
    }
}
impl GameTool for BuildBlueprintTool {
    fn name(&self) -> &str {
        "build_blueprint"
    }
    fn description(&self) -> &str {
        "按预定义蓝图名称建造（P2-1）。蓝图文件在 `blueprints/` 目录，\
         内置：small_shelter（3x3 木屋）/ farm_plot（9x9 农田）/ storage_corner（储物角）/ torch_pillar（标记柱）。\n\
         bot 自动：1) 查蓝图 → 2) 计算材料清单 → 3) 逐方块 goto+place。\n\
         参数：name 蓝图名，x/y/z 蓝图原点（相对坐标 dx/dy/dz 加上原点 = 实际世界坐标）。\n\
         示例：build_blueprint(name=\"torch_pillar\", x=100, y=64, z=-50) 在该坐标立一根火把柱。"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "蓝图名（如 small_shelter / farm_plot / storage_corner / torch_pillar）" },
                "x": { "type": "integer", "description": "蓝图原点 X 坐标（dx=0 的实际位置）" },
                "y": { "type": "integer", "description": "蓝图原点 Y 坐标" },
                "z": { "type": "integer", "description": "蓝图原点 Z 坐标" }
            },
            "required": ["name", "x", "y", "z"]
        })
    }
    fn effects(&self) -> ToolEffects {
        ToolEffects::write()
    }
    fn execute(
        &self,
        _call_id: &str,
        args: Value,
        _on_update: Option<craft_agent::core::tool::ToolUpdateFn>,
    ) -> anyhow::Result<ToolResult> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("缺少 name"))?
            .to_string();
        let x = args
            .get("x")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow::anyhow!("缺少 x"))? as i32;
        let y = args
            .get("y")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow::anyhow!("缺少 y"))? as i32;
        let z = args
            .get("z")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow::anyhow!("缺少 z"))? as i32;

        let bp = self
            .ctx
            .blueprints
            .get(&name)
            .ok_or_else(|| {
                let avail = self.ctx.blueprints.list_summary();
                anyhow::anyhow!("未知蓝图 '{name}'。可用蓝图：\n{avail}")
            })?
            .clone();

        // 先把材料清单回给 LLM（让它决定是否先采集）
        let materials = bp.material_summary();
        let bounds = bp.bounds();
        let abs_json = bp.instantiate(x, y, z);

        // 复用 BuildTool 的执行逻辑：把蓝图实例化的 JSON 当作普通 blueprint 参数执行
        let adapter = self.ctx.adapter.0.clone();
        let bp_value: serde_json::Value = serde_json::from_str(&abs_json)
            .map_err(|e| anyhow::anyhow!("蓝图实例化 JSON 解析失败: {e}"))?;
        let blocks = bp_value
            .get("blocks")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow::anyhow!("蓝图实例化后无 blocks 数组"))?;

        let mut results: Vec<String> = Vec::new();
        results.push(format!(
            "蓝图 '{name}' @({x},{y},{z}) 边界 dx{}..{} dy{}..{} dz{}..{} | 材料: {materials}",
            bounds.0, bounds.3, bounds.1, bounds.4, bounds.2, bounds.5
        ));

        for (i, block) in blocks.iter().enumerate() {
            let bx = block.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let by = block.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let bz = block.get("z").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let block_id = block.get("block").and_then(|v| v.as_str()).unwrap_or("");
            let goto_result = _exec_action(
                &adapter,
                MinecraftAction::Goto {
                    x: bx,
                    y: by,
                    z: bz,
                },
            );
            if goto_result.starts_with("错误") {
                results.push(format!("第{}个 (goto) 失败: {goto_result}", i + 1));
                break;
            }
            let place_result = _exec_action(
                &adapter,
                MinecraftAction::Place {
                    item: block_id.to_string(),
                    x: bx,
                    y: by,
                    z: bz,
                },
            );
            // agent_npc: успех — только «Placed … at (x,y,z)» ровно в эту клетку (без переноса
            // в другое место и без «命令超时»); иначе стоп и честный отчёт.
            let exact = format!("Placed {block_id} at ({x},{y},{z}).");
            if place_result.starts_with("错误") || !place_result.contains(&exact) || place_result.contains("已自动移到") {
                results.push(format!(
                    "第{}个 (place {block_id}) 失败: {place_result}",
                    i + 1
                ));
                break;
            }
            results.push(format!(
                "第{}个: placed {block_id} @({bx},{by},{bz})",
                i + 1
            ));
        }

        Ok(ToolResult {
            message: results.join("\n"),
            is_error: false,
            images: vec![],
        })
    }
}

/// 列出所有可用蓝图（P2-1）。
pub struct ListBlueprintsTool {
    ctx: Arc<AzaleaToolCtx>,
}
impl ListBlueprintsTool {
    pub fn new(ctx: Arc<AzaleaToolCtx>) -> Self {
        Self { ctx }
    }
}
impl GameTool for ListBlueprintsTool {
    fn name(&self) -> &str {
        "list_blueprints"
    }
    fn description(&self) -> &str {
        "列出所有可用蓝图名 + 描述 + 材料清单（P2-1）。无参数。\n\
         返回示例：\n\
         - small_shelter: 3x3 木屋 | 材料: oak_planks:5, oak_log:4, ...\n\
         - torch_pillar: 标记柱 | 材料: cobblestone:3, torch:1\n\n\
         用 build_blueprint(name=..., x=..., y=..., z=...) 实例化。"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({})
    }
    fn effects(&self) -> ToolEffects {
        ToolEffects::read()
    }
    fn execute(
        &self,
        _call_id: &str,
        _args: Value,
        _on_update: Option<craft_agent::core::tool::ToolUpdateFn>,
    ) -> anyhow::Result<ToolResult> {
        let items = self.ctx.blueprints.list();
        if items.is_empty() {
            return Ok(ToolResult {
                message: "无可用蓝图（blueprints/ 目录为空或未加载）".to_string(),
                is_error: false,
                images: vec![],
            });
        }
        let mut lines: Vec<String> = Vec::new();
        for (name, desc) in items {
            let materials = self
                .ctx
                .blueprints
                .get(&name)
                .map(|bp| bp.material_summary())
                .unwrap_or_default();
            lines.push(format!("- {name}: {desc} | 材料: {materials}"));
        }
        Ok(ToolResult {
            message: format!("可用蓝图 {} 个：\n{}", lines.len(), lines.join("\n")),
            is_error: false,
            images: vec![],
        })
    }
}

/// agent_npc: наполнить пустое ведро водой или лавой из источника рядом (≤32).
pub struct FillBucketTool {
    ctx: Arc<AzaleaToolCtx>,
}
impl FillBucketTool {
    pub fn new(ctx: Arc<AzaleaToolCtx>) -> Self {
        Self { ctx }
    }
}
impl GameTool for FillBucketTool {
    fn name(&self) -> &str {
        "fill_bucket"
    }
    fn description(&self) -> &str {
        "Наполнить пустое ведро (bucket): fluid = \"water\" или \"lava\". Сам находит источник в радиусе 32, подходит, набирает и проверяет."
    }
    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": { "fluid": { "type": "string", "enum": ["water", "lava"] } },
            "required": ["fluid"]
        })
    }
    fn effects(&self) -> ToolEffects {
        ToolEffects::write()
    }
    fn execute(
        &self,
        _call_id: &str,
        args: Value,
        _on_update: Option<craft_agent::core::tool::ToolUpdateFn>,
    ) -> anyhow::Result<ToolResult> {
        let fluid = args.get("fluid").and_then(|v| v.as_str()).unwrap_or("water").to_string();
        let r = _exec_action(&self.ctx.adapter.0, MinecraftAction::FillBucket { fluid });
        let ok = r.starts_with("Готово");
        Ok(ToolResult { message: r, is_error: !ok, images: vec![] })
    }
}

/// agent_npc: отлить обсидиан в клетку (лава в клетку, вода уровнем выше рядом, воду собрать).
pub struct CastObsidianTool {
    ctx: Arc<AzaleaToolCtx>,
}
impl CastObsidianTool {
    pub fn new(ctx: Arc<AzaleaToolCtx>) -> Self {
        Self { ctx }
    }
}
impl GameTool for CastObsidianTool {
    fn name(&self) -> &str {
        "cast_obsidian"
    }
    fn description(&self) -> &str {
        "Отлить обсидиан прямо в клетку (x,y,z) — для рамки портала, без кирки. Нужны lava_bucket и water_bucket; \
         у клетки должны быть твёрдые дно и стенки (4 бока), над ней свободно. Лава в клетку, вода рядом уровнем выше, вода собирается обратно."
    }
    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": { "x": { "type": "integer" }, "y": { "type": "integer" }, "z": { "type": "integer" } },
            "required": ["x", "y", "z"]
        })
    }
    fn effects(&self) -> ToolEffects {
        ToolEffects::write()
    }
    fn execute(
        &self,
        _call_id: &str,
        args: Value,
        _on_update: Option<craft_agent::core::tool::ToolUpdateFn>,
    ) -> anyhow::Result<ToolResult> {
        let g = |k: &str| args.get(k).and_then(|v| v.as_i64()).map(|n| n as i32);
        let (Some(x), Some(y), Some(z)) = (g("x"), g("y"), g("z")) else {
            anyhow::bail!("нужны x, y, z");
        };
        let r = _exec_action(&self.ctx.adapter.0, MinecraftAction::CastObsidian { x, y, z });
        let ok = r.starts_with("Готово");
        Ok(ToolResult { message: r, is_error: !ok, images: vec![] })
    }
}
