//! Create-world game-rule editor, using the installed game's labels and widgets.
use native_persistence::{
    game_rules::{RULES, RuleValue},
    world::FluidGameRules,
};

use crate::{
    chat_input::ChatInput,
    menu_assets::MenuAssets,
    menu_draw::{Canvas, Rect},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    Category(&'static str),
    Rule(usize),
}

struct Labels {
    category: String,
    name: String,
    description: String,
}

pub struct GameRulesUi {
    pub search: ChatInput,
    draft: FluidGameRules,
    inputs: Vec<Option<ChatInput>>,
    invalid: Vec<bool>,
    labels: Vec<Labels>,
    enabled: Vec<bool>,
    rows: Vec<Row>,
    last_search: String,
    scroll: usize,
    scroll_remainder: f64,
    dragging_scrollbar: bool,
}

impl GameRulesUi {
    pub fn new(rules: FluidGameRules, assets: Option<&MenuAssets>, features: &[String]) -> Self {
        let translate = |key: &str, fallback: &str| {
            assets.map_or_else(
                || fallback.to_owned(),
                |assets| assets.translate(key, fallback).to_owned(),
            )
        };
        let labels = RULES
            .iter()
            .map(|rule| {
                let category = format!("gamerule.category.minecraft.{}", rule.category);
                let name = format!("gamerule.minecraft.{}", rule.name);
                Labels {
                    category: translate(&category, &category),
                    name: translate(&name, &name),
                    description: translate(&format!("{name}.description"), ""),
                }
            })
            .collect();
        let enabled = RULES
            .iter()
            .map(|rule| {
                rule.required_feature
                    .is_none_or(|feature| features.iter().any(|enabled| enabled == feature))
            })
            .collect();
        let inputs = RULES
            .iter()
            .map(|rule| match rules.value(rule.name) {
                Some(RuleValue::Integer(value)) => Some(ChatInput::field(&value.to_string())),
                _ => None,
            })
            .collect();
        let mut ui = Self {
            search: ChatInput::field(""),
            draft: rules,
            inputs,
            invalid: vec![false; RULES.len()],
            labels,
            enabled,
            rows: Vec::new(),
            last_search: String::new(),
            scroll: 0,
            scroll_remainder: 0.0,
            dragging_scrollbar: false,
        };
        ui.rebuild_rows();
        ui
    }

    pub fn result(&self) -> Option<FluidGameRules> {
        (!self.invalid.iter().any(|&invalid| invalid)).then_some(self.draft)
    }

    pub fn input(&self, index: usize) -> Option<&ChatInput> {
        self.inputs.get(index)?.as_ref()
    }

    pub fn input_mut(&mut self, index: usize) -> Option<&mut ChatInput> {
        self.inputs.get_mut(index)?.as_mut()
    }

    pub fn is_integer(&self, index: usize) -> bool {
        self.input(index).is_some()
    }

    pub fn toggle(&mut self, index: usize) {
        let Some(rule) = RULES.get(index) else { return };
        if !self.enabled[index] {
            return;
        }
        if let Some(RuleValue::Boolean(value)) = self.draft.value(rule.name) {
            self.draft
                .set_value(rule.name, RuleValue::Boolean(!value))
                .expect("boolean rule");
        }
    }

    /// Match Brigadier's integer reader, including its rejection of `+` and
    /// trailing characters. Invalid text stays visible until corrected.
    pub fn changed_integer(&mut self, index: usize) {
        let Some(rule) = RULES.get(index) else { return };
        let Some(input) = self.input(index) else {
            return;
        };
        let text = input.value();
        let value = rule.parse_integer(text);
        self.invalid[index] = value.is_none();
        if let Some(value) = value {
            self.draft
                .set_value(rule.name, RuleValue::Integer(value))
                .expect("validated rule");
        }
    }

    pub fn changed_search(&mut self, height: i32) {
        if self.last_search != self.search.value() {
            self.last_search = self.search.value().to_owned();
            self.rebuild_rows();
            self.scroll = self
                .scroll
                .min(self.rows.len().saturating_sub(Self::visible_rows(height)));
        }
    }

    fn rebuild_rows(&mut self) {
        let query = self.search.value().to_lowercase();
        self.rows.clear();
        for category in [
            "chat", "drops", "misc", "mobs", "player", "spawning", "updates",
        ] {
            let mut category_added = false;
            for (index, rule) in RULES.iter().enumerate() {
                let labels = &self.labels[index];
                if !self.enabled[index]
                    || rule.category != category
                    || !(query.is_empty()
                        || rule.name.contains(&query)
                        || labels.name.to_lowercase().contains(&query)
                        || labels.category.to_lowercase().contains(&query)
                        || labels.description.to_lowercase().contains(&query))
                {
                    continue;
                }
                if !category_added {
                    self.rows.push(Row::Category(category));
                    category_added = true;
                }
                self.rows.push(Row::Rule(index));
            }
        }
    }

    pub fn search_rect(width: i32) -> Rect {
        Rect {
            x: width / 2 - 100,
            y: 17,
            w: 200,
            h: 15,
        }
    }

    fn list_rect(width: i32, height: i32) -> Rect {
        Rect {
            x: width / 2 - 110,
            y: 36,
            w: 220,
            h: (height - 69).max(0),
        }
    }

    fn visible_rows(height: i32) -> usize {
        ((height - 69).max(0) / 24) as usize
    }

    pub fn controls(
        &self,
        width: i32,
        height: i32,
        assets: Option<&MenuAssets>,
    ) -> Vec<(usize, Rect, String)> {
        let list = Self::list_rect(width, height);
        self.rows
            .iter()
            .skip(self.scroll)
            .take(Self::visible_rows(height))
            .enumerate()
            .filter_map(|(row, entry)| {
                let Row::Rule(index) = *entry else {
                    return None;
                };
                let label = match self.draft.value(RULES[index].name) {
                    Some(RuleValue::Boolean(value)) => {
                        let (key, fallback) = if value {
                            ("options.on", "ON")
                        } else {
                            ("options.off", "OFF")
                        };
                        assets.map_or_else(
                            || fallback.to_owned(),
                            |assets| assets.translate(key, fallback).to_owned(),
                        )
                    }
                    _ => String::new(),
                };
                Some((
                    index,
                    Rect {
                        x: list.x + list.w - 45,
                        y: list.y + row as i32 * 24 + 2,
                        w: 44,
                        h: 20,
                    },
                    label,
                ))
            })
            .collect()
    }

    pub fn scroll_by(&mut self, amount: f64, height: i32) {
        if !amount.is_finite() {
            return;
        }
        self.scroll_remainder += amount;
        let steps = self.scroll_remainder.trunc() as i32;
        self.scroll_remainder -= f64::from(steps);
        self.scroll = self
            .scroll
            .saturating_add_signed(-(steps as isize))
            .min(self.rows.len().saturating_sub(Self::visible_rows(height)));
    }

    pub fn rule_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.rows.iter().filter_map(|row| match row {
            Row::Rule(index) => Some(*index),
            Row::Category(_) => None,
        })
    }

    pub fn ensure_visible(&mut self, index: usize, height: i32) {
        let Some(row) = self
            .rows
            .iter()
            .position(|entry| *entry == Row::Rule(index))
        else {
            return;
        };
        let visible = Self::visible_rows(height).max(1);
        if row < self.scroll {
            self.scroll = row;
        } else if row >= self.scroll + visible {
            self.scroll = row + 1 - visible;
        }
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(visible));
    }

    fn scrollbar(&self, width: i32, height: i32) -> Option<(Rect, Rect)> {
        let list = Self::list_rect(width, height);
        let visible = Self::visible_rows(height);
        if self.rows.len() <= visible || list.h <= 0 {
            return None;
        }
        let thumb_height =
            (list.h * list.h / (self.rows.len() as i32 * 24)).clamp(32.min(list.h), list.h);
        let thumb_y = list.y
            + self.scroll as i32 * (list.h - thumb_height) / (self.rows.len() - visible) as i32;
        Some((
            Rect {
                x: width / 2 + 120,
                y: list.y,
                w: 6,
                h: list.h,
            },
            Rect {
                x: width / 2 + 120,
                y: thumb_y,
                w: 6,
                h: thumb_height,
            },
        ))
    }

    pub fn start_scrollbar(&mut self, width: i32, height: i32, cursor: (i32, i32)) -> bool {
        if self
            .scrollbar(width, height)
            .is_some_and(|(track, _)| track.contains(cursor.0, cursor.1))
        {
            self.dragging_scrollbar = true;
            self.drag_scrollbar(width, height, cursor.1);
            true
        } else {
            false
        }
    }

    pub fn drag_scrollbar(&mut self, width: i32, height: i32, y: i32) -> bool {
        if !self.dragging_scrollbar {
            return false;
        }
        if let Some((track, thumb)) = self.scrollbar(width, height) {
            let max = self.rows.len().saturating_sub(Self::visible_rows(height));
            let range = (track.h - thumb.h).max(1);
            self.scroll = (((y - track.y - thumb.h / 2).clamp(0, range) as f64 / f64::from(range))
                * max as f64)
                .round() as usize;
        }
        true
    }

    pub fn release(&mut self) {
        self.dragging_scrollbar = false;
    }

    pub fn hovered_rule(&self, width: i32, height: i32, cursor: (i32, i32)) -> Option<usize> {
        let list = Self::list_rect(width, height);
        if !list.contains(cursor.0, cursor.1) {
            return None;
        }
        let visible_row = ((cursor.1 - list.y) / 24) as usize;
        if visible_row >= Self::visible_rows(height) {
            return None;
        }
        let Some(Row::Rule(index)) = self.rows.get(self.scroll + visible_row).copied() else {
            return None;
        };
        Some(index)
    }

    pub fn draw_tooltip(&self, canvas: &mut Canvas, assets: &MenuAssets, cursor: (i32, i32)) {
        use crate::text_component::{Span, Style};
        let Some(index) = self.hovered_rule(canvas.width, canvas.height, cursor) else {
            return;
        };
        let rule = &RULES[index];
        let mut lines = vec![vec![Span {
            text: rule.name.to_owned(),
            style: Style {
                color: Some([255, 255, 85]),
                ..Default::default()
            },
        }]];
        if !self.labels[index].description.is_empty() {
            lines.extend(
                crate::chat_hud::wrap_hover_text(canvas, assets, &self.labels[index].description)
                    .into_iter()
                    .map(|text| {
                        vec![Span {
                            text,
                            style: Style::default(),
                        }]
                    }),
            );
        }
        let value = match rule.kind.default_value() {
            RuleValue::Boolean(value) => value.to_string(),
            RuleValue::Integer(value) => value.to_string(),
        };
        let default = assets
            .translate("editGamerule.default", "Default: %s")
            .replace("%1$s", &value)
            .replace("%s", &value);
        lines.push(vec![Span {
            text: default,
            style: Style {
                color: Some([170, 170, 170]),
                ..Default::default()
            },
        }]);
        crate::tooltip::draw_components(canvas, assets, cursor, &lines);
    }

    pub fn draw(
        &self,
        canvas: &mut Canvas,
        assets: &MenuAssets,
        search_focused: bool,
        focused_rule: Option<usize>,
        caret_visible: bool,
    ) {
        let (w, h) = (canvas.width, canvas.height);
        canvas.text_centered(
            Some(assets),
            w / 2,
            4,
            assets.translate("editGamerule.title", "Edit Game Rules"),
            [255, 255, 255],
        );
        self.search.draw_field(
            canvas,
            assets,
            Self::search_rect(w),
            search_focused,
            search_focused && caret_visible,
            assets.translate("gui.game_rule.search", "Search..."),
        );
        let list = Self::list_rect(w, h);
        for (row, entry) in self
            .rows
            .iter()
            .skip(self.scroll)
            .take(Self::visible_rows(h))
            .enumerate()
        {
            let y = list.y + row as i32 * 24 + 2;
            match *entry {
                Row::Category(category) => {
                    let label = RULES
                        .iter()
                        .position(|rule| rule.category == category)
                        .map(|index| self.labels[index].category.as_str())
                        .unwrap_or(category);
                    canvas.text(Some(assets), list.x, y + 5, label, [255, 255, 85]);
                    let width = canvas.text_width(Some(assets), label);
                    canvas.fill(
                        Rect {
                            x: list.x,
                            y: y + 14,
                            w: width,
                            h: 1,
                        },
                        [255, 255, 85, 255],
                    );
                }
                Row::Rule(index) => {
                    let label = &self.labels[index].name;
                    let lines = wrap_label(canvas, assets, label, 170);
                    if lines.len() == 1 {
                        canvas.text(Some(assets), list.x, y + 5, &lines[0], [255, 255, 255]);
                    } else {
                        for (line, text) in lines.iter().take(2).enumerate() {
                            canvas.text(
                                Some(assets),
                                list.x,
                                y + line as i32 * 10,
                                text,
                                [255, 255, 255],
                            );
                        }
                    }
                    if let Some(input) = self.input(index) {
                        let rect = Rect {
                            x: list.x + list.w - 45,
                            y,
                            w: 44,
                            h: 20,
                        };
                        input.draw_field_colored(
                            canvas,
                            assets,
                            rect,
                            focused_rule == Some(index),
                            focused_rule == Some(index) && caret_visible,
                            "",
                            if self.invalid[index] {
                                [255, 0, 0]
                            } else {
                                [224, 224, 224]
                            },
                        );
                    }
                }
            }
        }
        if let Some((track, thumb)) = self.scrollbar(w, h) {
            canvas.gui_sprite(
                &assets.scroller_background.image,
                track,
                assets.scroller_background.scaling,
            );
            canvas.gui_sprite(&assets.scroller.image, thumb, assets.scroller.scaling);
        }
    }
}

fn wrap_label(canvas: &Canvas, assets: &MenuAssets, text: &str, max_width: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() && lines.len() < 2 {
        let prefix = canvas.text_prefix_by_width(Some(assets), rest, max_width);
        let mut end = prefix.len();
        if end == 0 {
            end = rest.chars().next().unwrap().len_utf8();
        }
        if end < rest.len()
            && let Some((index, space)) = rest[..end]
                .char_indices()
                .rev()
                .find(|(_, ch)| ch.is_whitespace())
        {
            end = index + space.len_utf8();
        }
        lines.push(rest[..end].trim_end().to_owned());
        rest = rest[end..].trim_start();
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::KeyCode;

    #[test]
    fn editing_search_and_cancel_preserve_original_rules() {
        let original = FluidGameRules::default();
        let mut ui = GameRulesUi::new(original, None, &[]);
        assert_eq!(
            ui.rows
                .iter()
                .filter(|row| matches!(row, Row::Rule(_)))
                .count(),
            58
        );
        let index = RULES
            .iter()
            .position(|rule| rule.name == "keep_inventory")
            .unwrap();
        ui.toggle(index);
        assert_eq!(
            ui.result().unwrap().value("keep_inventory"),
            Some(RuleValue::Boolean(true))
        );
        assert_eq!(
            original.value("keep_inventory"),
            Some(RuleValue::Boolean(false))
        );
        ui.search.insert("keep_inventory");
        ui.changed_search(240);
        assert_eq!(ui.rows, [Row::Category("player"), Row::Rule(index)]);
    }

    #[test]
    fn invalid_integer_disables_done_without_losing_the_last_valid_value() {
        let mut ui = GameRulesUi::new(FluidGameRules::default(), None, &[]);
        let index = RULES
            .iter()
            .position(|rule| rule.name == "max_snow_accumulation_height")
            .unwrap();
        let input = ui.input_mut(index).unwrap();
        input.key(KeyCode::KeyA, true, false);
        input.insert("9");
        ui.changed_integer(index);
        assert!(ui.result().is_none());
        let input = ui.input_mut(index).unwrap();
        input.key(KeyCode::KeyA, true, false);
        input.insert("8");
        ui.changed_integer(index);
        assert_eq!(
            ui.result().unwrap().value("max_snow_accumulation_height"),
            Some(RuleValue::Integer(8))
        );
    }

    #[test]
    fn experimental_rule_is_only_shown_when_its_feature_is_enabled() {
        let feature = "minecraft:minecart_improvements".to_owned();
        let ui = GameRulesUi::new(FluidGameRules::default(), None, &[feature]);
        assert_eq!(
            ui.rows
                .iter()
                .filter(|row| matches!(row, Row::Rule(_)))
                .count(),
            59
        );
    }

    #[test]
    #[ignore = "requires Minecraft 26.3 and a Java 25 JDK"]
    fn installed_english_rule_labels_match_java() -> anyhow::Result<()> {
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let assets = MenuAssets::load_with_language(&game, &[], Some("en_us"))?;
        let ui = GameRulesUi::new(FluidGameRules::default(), Some(&assets), &[]);
        let entries: Vec<_> = RULES
            .iter()
            .zip(&ui.labels)
            .map(|(rule, labels)| {
                serde_json::json!({
                    "id": rule.name,
                    "name": labels.name,
                    "category": labels.category,
                    "description": labels.description,
                })
            })
            .collect();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        anyhow::ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("GameRulesLabelsOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/GameRulesLabelsOracle.java"),
        )?;
        let expected = temp.path().join("labels.json");
        std::fs::write(&expected, serde_json::to_vec(&entries)?)?;
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("libraries missing"))?
        {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths)?;
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"
            ))
            .join("bin");
        let output = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "Java compilation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("GameRulesLabelsOracle")
            .arg(expected)
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "Java comparison failed: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 assets"]
    fn installed_assets_render_game_rule_rows_within_the_list() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let assets = MenuAssets::load(&game, &[]).unwrap();
        let ui = GameRulesUi::new(FluidGameRules::default(), Some(&assets), &[]);
        let (w, h) = (480, 270);
        let mut canvas = Canvas::new(w, h);
        canvas.tiled(&assets.background);
        ui.draw(&mut canvas, &assets, true, None, true);
        for (index, rect, label) in ui.controls(w as i32, h as i32, Some(&assets)) {
            assert!(rect.y >= 36 && rect.y + rect.h <= h as i32 - 33);
            if !ui.is_integer(index) {
                canvas.button(Some(&assets), rect, true, false, &label);
            }
        }
        for (rect, key, fallback) in [
            (
                Rect {
                    x: w as i32 / 2 - 154,
                    y: h as i32 - 27,
                    w: 150,
                    h: 20,
                },
                "gui.done",
                "Done",
            ),
            (
                Rect {
                    x: w as i32 / 2 + 4,
                    y: h as i32 - 27,
                    w: 150,
                    h: 20,
                },
                "gui.cancel",
                "Cancel",
            ),
        ] {
            canvas.button(
                Some(&assets),
                rect,
                true,
                false,
                assets.translate(key, fallback),
            );
        }
        assert!(canvas.pixels.iter().any(|pixel| *pixel != 0));
        if let Some(path) = std::env::var_os("RECRAFT_GAME_RULES_TEST_IMAGE") {
            let image = image::RgbaImage::from_fn(w, h, |x, y| {
                let pixel = canvas.pixels[(y * w + x) as usize];
                image::Rgba([
                    (pixel >> 16) as u8,
                    (pixel >> 8) as u8,
                    pixel as u8,
                    (pixel >> 24) as u8,
                ])
            });
            image.save(path).unwrap();
        }
    }

    #[test]
    fn keyboard_focus_scrolls_to_rules_outside_the_view() {
        let mut ui = GameRulesUi::new(FluidGameRules::default(), None, &[]);
        let last = ui.rule_indices().last().unwrap();
        ui.ensure_visible(last, 240);
        assert!(
            ui.controls(320, 240, None)
                .iter()
                .any(|(index, _, _)| *index == last)
        );
        let first = ui.rule_indices().next().unwrap();
        ui.ensure_visible(first, 240);
        assert!(
            ui.controls(320, 240, None)
                .iter()
                .any(|(index, _, _)| *index == first)
        );
    }
}
