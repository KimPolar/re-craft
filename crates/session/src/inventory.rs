//! Item stacks and the ordinary container pickup operation.
//!
//! Item-specific click overrides (for example bundles) and recipe result slots
//! require their own handlers; callers must not treat this as those handlers.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use glam::IVec3;
use native_core::random::LegacyRandom;
use native_persistence::nbt::{JavaString, Tag};
use native_resources::{
    enchantments::{EquipmentSlot, OxygenEnchantments},
    packs::ResourceId,
    recipes::{
        BannerDuplicateRecipe, CraftingCandidate, CraftingRecipe, CraftingRecipes,
        RecipeBookInventory, ShieldDecorationRecipe,
    },
};

#[derive(Clone, Debug, PartialEq)]
pub struct ItemStack {
    id: String,
    count: u32,
    max_count: Option<u32>,
    components: Tag,
}

const DYE_COLORS: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

fn banner_color(id: &str) -> Option<&str> {
    let color = id.strip_prefix("minecraft:")?.strip_suffix("_banner")?;
    DYE_COLORS.contains(&color).then_some(color)
}

pub(crate) fn is_banner_item(id: &str) -> bool {
    banner_color(id).is_some()
}

/// Item component presence controls block-transform interaction priority.
pub(crate) fn has_blocks_attacks(item: &ItemStack) -> bool {
    item.components().get("!minecraft:blocks_attacks").is_none()
        && (item.id() == "minecraft:shield"
            || item.components().get("minecraft:blocks_attacks").is_some())
}

fn valid_base_color(value: &Tag) -> bool {
    matches!(value, Tag::String(color) if DYE_COLORS.iter().any(|name| color.matches(name)))
}

fn valid_banner_patterns(value: &Tag) -> bool {
    let Tag::List {
        element_type,
        values,
    } = value
    else {
        return false;
    };
    if *element_type != native_persistence::nbt::TagType::Compound
        && !(values.is_empty() && *element_type == native_persistence::nbt::TagType::End)
    {
        return false;
    }
    values.iter().all(|layer| {
        let Tag::Compound(fields) = layer else {
            return false;
        };
        if fields.len() != 2 {
            return false;
        }
        let valid_id = |value: &Tag| match value {
            Tag::String(value) => String::from_utf16(&value.0)
                .ok()
                .is_some_and(|id| ResourceId::parse(&id).is_ok()),
            _ => false,
        };
        let valid_pattern = match layer.get("pattern") {
            Some(pattern @ Tag::String(_)) => valid_id(pattern),
            Some(Tag::Compound(fields)) if fields.len() == 2 => {
                let pattern = layer.get("pattern").unwrap();
                pattern.get("asset_id").is_some_and(valid_id)
                    && matches!(pattern.get("translation_key"), Some(Tag::String(_)))
            }
            _ => false,
        };
        let Some(Tag::String(color)) = layer.get("color") else {
            return false;
        };
        valid_pattern && DYE_COLORS.iter().any(|name| color.matches(name))
    })
}

impl ItemStack {
    /// `components` is the effective component map, not just its saved patch.
    /// Callers must resolve the item's prototype before creating the stack.
    pub fn new(id: String, count: u32, max_count: u32, components: Tag) -> Option<Self> {
        if id.is_empty()
            || count == 0
            || count > i32::MAX as u32
            || !(1..=99).contains(&max_count)
            || !matches!(components, Tag::Compound(_))
        {
            return None;
        }
        Some(Self {
            id,
            count,
            max_count: Some(max_count),
            components,
        })
    }

    /// Retain a saved component patch until the item's prototype is available.
    /// An unresolved stack cannot participate in pickup or placement.
    pub fn unresolved(id: String, count: u32, components: Tag) -> Option<Self> {
        if id.is_empty() || !(1..=99).contains(&count) || !matches!(components, Tag::Compound(_)) {
            return None;
        }
        Some(Self {
            id,
            count,
            max_count: None,
            components,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn count(&self) -> u32 {
        self.count
    }
    pub(crate) fn with_count(&self, count: u32) -> Option<Self> {
        if count == 0 || count > i32::MAX as u32 {
            return None;
        }
        let mut stack = self.clone();
        stack.count = count;
        Some(stack)
    }
    pub fn max_count(&self) -> Option<u32> {
        self.max_count
    }
    pub fn components(&self) -> &Tag {
        &self.components
    }

    /// Replace an existing tracker without changing any other saved component.
    pub(crate) fn with_lodestone_tracker(
        &self,
        tracker: &crate::lodestone::Tracker,
    ) -> Option<Self> {
        if self.id != "minecraft:compass" {
            return None;
        }
        let mut item = self.clone();
        let Tag::Compound(fields) = &mut item.components else {
            return None;
        };
        if fields
            .iter()
            .any(|(name, _)| name.matches("!minecraft:lodestone_tracker"))
        {
            return None;
        }
        let mut matches = fields
            .iter_mut()
            .filter(|(name, _)| name.matches("minecraft:lodestone_tracker"));
        let (_, value) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        *value = tracker.to_nbt();
        Some(item)
    }

    /// Whether the item displays the Java 26.3 enchantment glint. Saved stacks
    /// may still contain a component patch rather than the complete prototype.
    pub fn has_glint(&self) -> bool {
        if let Some(Tag::Byte(value)) = self.components.get("minecraft:enchantment_glint_override")
        {
            return *value != 0;
        }
        if self
            .components
            .get("!minecraft:enchantment_glint_override")
            .is_none()
            && matches!(
                self.id.as_str(),
                "minecraft:enchanted_golden_apple"
                    | "minecraft:experience_bottle"
                    | "minecraft:written_book"
                    | "minecraft:nether_star"
                    | "minecraft:enchanted_book"
                    | "minecraft:end_crystal"
                    | "minecraft:debug_stick"
            )
        {
            return true;
        }
        if self.id == "minecraft:compass"
            && self.components.get("minecraft:lodestone_tracker").is_some()
            && self
                .components
                .get("!minecraft:lodestone_tracker")
                .is_none()
        {
            return true;
        }
        matches!(
            self.components.get("minecraft:enchantments"),
            Some(Tag::Compound(enchantments)) if !enchantments.is_empty()
        )
    }

    /// Vanilla durability bar for known prototypes and supported component patches.
    pub fn durability_bar(&self) -> Option<(u32, [u8; 3])> {
        if self.components.get("minecraft:unbreakable").is_some()
            || self.components.get("!minecraft:max_damage").is_some()
            || self.components.get("!minecraft:damage").is_some()
        {
            return None;
        }
        let maximum = match self.components.get("minecraft:max_damage") {
            Some(Tag::Int(maximum)) if *maximum > 0 => *maximum as u32,
            Some(_) => return None,
            None => ordinary_item_default_durability(&self.id).or_else(|| {
                crate::equippable::vanilla_equipment(&self.id).and_then(|item| item.2)
            })?,
        };
        let damage = self
            .components
            .get("minecraft:damage")?
            .as_java_int()?
            .clamp(0, maximum as i32);
        if damage == 0 {
            return None;
        }
        let width = (13.0_f32 - damage as f32 * 13.0 / maximum as f32)
            .round()
            .clamp(0.0, 13.0) as u32;
        let fraction = ((maximum as f32 - damage as f32) / maximum as f32).max(0.0);
        let hue = fraction / 3.0 * 6.0;
        let sector = hue as u32;
        let f = hue - sector as f32;
        let color = match sector {
            0 => [255, ((1.0 - (1.0 - f)) * 255.0) as u8, 0],
            1 => [((1.0 - f) * 255.0) as u8, 255, 0],
            _ => [0, 255, 0],
        };
        Some((width, color))
    }

    pub fn same_item_and_components(&self, other: &Self) -> bool {
        self.max_count.is_some()
            && self.id == other.id
            && self.max_count == other.max_count
            && (equal_tag(&self.components, &other.components)
                || (is_banner_item(&self.id)
                    && max_component_consistent(self)
                    && max_component_consistent(other)
                    && banner_components_equal(&self.components, &other.components))
                || (matches!(
                    self.id.as_str(),
                    "minecraft:potion" | "minecraft:tipped_arrow"
                ) && max_component_consistent(self)
                    && max_component_consistent(other)
                    && crate::equippable::saved_ordinary_max_with_enchantments(
                        self.id(),
                        &self.components,
                    ) == self.max_count
                    && crate::equippable::saved_ordinary_max_with_enchantments(
                        other.id(),
                        &other.components,
                    ) == other.max_count
                    && potion_components_equal(&self.components, &other.components))
                || (max_component_consistent(self)
                    && max_component_consistent(other)
                    && matches!((&self.components, &other.components), (Tag::Compound(a), Tag::Compound(b)) if equal_compounds(a, b, true))))
    }
}

fn repair_damage(item: &ItemStack) -> anyhow::Result<Option<i32>> {
    use anyhow::{Context, ensure};
    ensure!(item.max_count.is_some(), "unresolved equipped item");
    if item.components.get("minecraft:unbreakable").is_some()
        || item.components.get("!minecraft:max_damage").is_some()
    {
        return Ok(None);
    }
    let damage = match item.components.get("minecraft:damage") {
        None | Some(Tag::Int(0)) => return Ok(None),
        Some(Tag::Int(value)) if *value > 0 => *value,
        _ => anyhow::bail!("invalid item damage"),
    };
    let max = match item.components.get("minecraft:max_damage") {
        Some(Tag::Int(value)) if *value > 0 => *value,
        Some(_) => anyhow::bail!("invalid maximum durability"),
        None => ordinary_item_default_durability(item.id())
            .or_else(|| crate::equippable::vanilla_equipment(item.id()).and_then(|item| item.2))
            .and_then(|value| i32::try_from(value).ok())
            .context("unknown item durability")?,
    };
    Ok(Some(damage.min(max)))
}

pub(crate) fn item_enchantments(item: &ItemStack) -> anyhow::Result<Vec<(ResourceId, u32)>> {
    use anyhow::{Context, ensure};
    let Some(enchantments) = item.components.get("minecraft:enchantments") else {
        return Ok(Vec::new());
    };
    let Tag::Compound(entries) = enchantments else {
        anyhow::bail!("item enchantments are not a compound")
    };
    let mut ids = BTreeSet::new();
    let mut result = Vec::with_capacity(entries.len());
    for (name, level) in entries {
        let id =
            ResourceId::parse(&String::from_utf16(&name.0).context("invalid enchantment ID")?)?;
        ensure!(ids.insert(id.clone()), "duplicate enchantment");
        let level = level
            .as_java_int()
            .filter(|level| (1..=255).contains(level))
            .context("invalid enchantment level")? as u32;
        result.push((id, level));
    }
    Ok(result)
}

/// Java iterates enchantments in a holder-identity hash map, so NBT order is
/// not a reliable execution order. Accept multiple effects only when every
/// possible order produces the same intermediate values and uniform RNG state.
/// The callback may consume uniform random values but must leave the cached
/// Gaussian untouched.
fn resolve_enchantment_effect_order(
    enchantments: &[(ResourceId, u32)],
    value: f32,
    random: &LegacyRandom,
    mut apply: impl FnMut(&ResourceId, u32, f32, &mut LegacyRandom) -> anyhow::Result<(f32, bool)>,
) -> anyhow::Result<(f32, LegacyRandom)> {
    use anyhow::ensure;

    #[derive(Clone)]
    struct EffectState {
        value: f32,
        random: LegacyRandom,
    }

    impl EffectState {
        fn same_as(&self, other: &Self) -> bool {
            self.value.to_bits() == other.value.to_bits()
                && self.random.state() == other.random.state()
        }
    }

    let initial = EffectState {
        value,
        random: random.clone(),
    };
    let mut active = Vec::new();
    let mut first = None;
    for (id, level) in enchantments {
        let mut candidate = initial.clone();
        let (value, has_effect) = apply(id, *level, candidate.value, &mut candidate.random)?;
        candidate.value = value;
        if has_effect {
            active.push((id, *level));
            first = Some(candidate);
        } else {
            ensure!(
                candidate.same_as(&initial),
                "inactive enchantment changed state"
            );
        }
    }
    if active.is_empty() {
        return Ok((initial.value, initial.random));
    }
    if active.len() == 1 {
        let result = first.expect("an active effect was evaluated");
        return Ok((result.value, result.random));
    }

    // Bound work for data packs with arbitrarily many enchantments. The usual
    // zero- and one-effect cases above never allocate the subset table.
    const MAX_ACTIVE_EFFECTS: usize = 10;
    ensure!(
        active.len() <= MAX_ACTIVE_EFFECTS,
        "too many enchantments to verify their iteration order"
    );
    let count = 1_usize << active.len();
    let mut states = vec![None; count];
    states[0] = Some(initial);
    for mask in 0..count {
        let state = states[mask]
            .clone()
            .expect("each enchantment subset is reachable");
        for (index, (id, level)) in active.iter().enumerate() {
            let bit = 1_usize << index;
            if mask & bit != 0 {
                continue;
            }
            let mut candidate = state.clone();
            let (value, has_effect) = apply(id, *level, candidate.value, &mut candidate.random)?;
            ensure!(has_effect, "enchantment effect changed during evaluation");
            candidate.value = value;
            let next = &mut states[mask | bit];
            if let Some(previous) = next {
                ensure!(
                    previous.same_as(&candidate),
                    "enchantment effects depend on unknown Java iteration order"
                );
            } else {
                *next = Some(candidate);
            }
        }
    }
    let result = states.pop().flatten().expect("all effects were evaluated");
    Ok((result.value, result.random))
}

fn quick_craft_amount(carried: &ItemStack, slots: usize, button: ClickButton) -> u32 {
    match button {
        ClickButton::Primary => ((carried.count as f32 / slots as f32).floor()) as u32,
        ClickButton::Secondary => 1,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickButton {
    Primary,
    Secondary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryPointerTarget {
    Slot(PlayerSlot),
    Outside,
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryPointerEvent {
    Press {
        target: InventoryPointerTarget,
        button: ClickButton,
        shift: bool,
    },
    Move {
        slot: PlayerSlot,
    },
    Release {
        target: InventoryPointerTarget,
        button: ClickButton,
        shift: bool,
    },
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerSlot {
    /// Hotbar 0–8, followed by the three main inventory rows 9–35.
    Storage(u8),
    /// The active 2×2 or 3×3 crafting grid in reading order.
    Crafting(u8),
    CraftResult,
    Armor(u8),
    Offhand,
    /// Slot in the open single or double chest.
    Chest(u8),
}

fn armor_slot(index: u8) -> Option<EquipmentSlot> {
    Some(match index {
        0 => EquipmentSlot::Head,
        1 => EquipmentSlot::Chest,
        2 => EquipmentSlot::Legs,
        3 => EquipmentSlot::Feet,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryMenu {
    Player,
    /// Absolute block position, retained across loaded-world origin shifts.
    CraftingTable {
        position: IVec3,
    },
    Chest {
        position: IVec3,
        other: Option<IVec3>,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct ChestInventory {
    position: IVec3,
    other: Option<IVec3>,
    slots: Vec<Option<ItemStack>>,
    title: Option<String>,
    title_component: Option<Arc<Tag>>,
}

/// The player's saved recipe-book state; unknown recipe IDs remain preserved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecipeBookState {
    pub known: BTreeSet<ResourceId>,
    pub highlighted: BTreeSet<ResourceId>,
    pub open: bool,
    pub filtering: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecipeBookPlacement {
    Unchanged,
    Placed,
    Ghost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerMode {
    Tracking,
    ReleaseOnly,
    SuppressRelease,
}

#[derive(Clone, Debug, PartialEq)]
struct PointerGesture {
    button: ClickButton,
    mode: PointerMode,
    slots: Vec<PlayerSlot>,
}

pub struct QuickCraftSlotPreview {
    pub slot: PlayerSlot,
    /// A single selected slot is hidden while dragging, like the Java screen.
    pub item: Option<ItemStack>,
    pub capped: bool,
}

pub struct QuickCraftPreview {
    pub slots: Vec<QuickCraftSlotPreview>,
    pub carried: Option<ItemStack>,
    pub exhausted: bool,
}

pub(crate) enum PointerRelease {
    None,
    Click,
    Slot(PlayerSlot),
    Distributed { crafting: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerInventory {
    storage: [Option<ItemStack>; 36],
    crafting: [Option<ItemStack>; 9],
    craft_result: Option<ItemStack>,
    /// Source returned by a special recipe, cached with its displayed result.
    craft_remainder_source: Option<usize>,
    armor: [Option<ItemStack>; 4],
    offhand: Option<ItemStack>,
    chest: Option<ChestInventory>,
    cursor: Option<ItemStack>,
    selected: u8,
    menu: Option<InventoryMenu>,
    recipe_book: Arc<RecipeBookState>,
    ghost_recipe: Option<ResourceId>,
    pointer: Option<PointerGesture>,
    revision: u64,
    enchantments: Option<Arc<OxygenEnchantments>>,
}

/// Inventory stacks scatter on death; closing a container may separately
/// return its inputs or throw overflow along the player's view direction.
pub(crate) struct DeathDrops {
    pub inventory: Vec<ItemStack>,
    pub container_overflow: Vec<ItemStack>,
    pub retained_without_keep: bool,
}

impl Default for PlayerInventory {
    fn default() -> Self {
        Self {
            storage: std::array::from_fn(|_| None),
            crafting: std::array::from_fn(|_| None),
            craft_result: None,
            craft_remainder_source: None,
            armor: std::array::from_fn(|_| None),
            offhand: None,
            chest: None,
            cursor: None,
            selected: 0,
            menu: None,
            recipe_book: Arc::new(RecipeBookState::default()),
            ghost_recipe: None,
            pointer: None,
            revision: 0,
            enchantments: None,
        }
    }
}

impl PlayerInventory {
    fn apply_enchantment_damage(
        &self,
        item: &ItemStack,
        value: f32,
        random: &LegacyRandom,
    ) -> anyhow::Result<(f32, LegacyRandom)> {
        use anyhow::Context;

        let enchantments = item_enchantments(item)?;
        if enchantments.is_empty() {
            return Ok((value, random.clone()));
        }
        let registry = self
            .enchantments
            .as_ref()
            .context("active enchantment registry is unavailable")?;
        // A data pack can make a single effect consume up to a million draws.
        // Do not multiply that work across every ordering on the game thread.
        // The existing single-effect path keeps its original limits.
        const MAX_ORDER_CHECK_DRAWS: usize = 65_536;
        let mut draws = 0_usize;
        let mut first_effect = None::<ResourceId>;
        let mut multiple_effects = false;
        resolve_enchantment_effect_order(&enchantments, value, random, |id, level, value, rng| {
            let (value, affected) =
                registry.apply_item_damage(id, level, item.id(), value, &mut || {
                    draws = draws.saturating_add(1);
                    rng.next_float()
                })?;
            if affected {
                if let Some(first) = &first_effect {
                    multiple_effects |= first != id;
                } else {
                    first_effect = Some(id.clone());
                }
            }
            anyhow::ensure!(
                !multiple_effects || draws <= MAX_ORDER_CHECK_DRAWS,
                "too many random draws to verify enchantment iteration order"
            );
            Ok((value, affected))
        })
    }

    /// Apply a location effect's durability change to one equipped stack.
    /// Inventory and RNG are committed together after all components resolve.
    pub(crate) fn change_equipped_item_damage(
        &mut self,
        slot: PlayerSlot,
        amount: i32,
        infinite_materials: bool,
        random: &mut LegacyRandom,
    ) -> anyhow::Result<bool> {
        use anyhow::ensure;
        ensure!(
            matches!(slot, PlayerSlot::Armor(0..=3) | PlayerSlot::Offhand)
                || matches!(slot, PlayerSlot::Storage(index) if index == self.selected),
            "location effect item is not in an equipment slot"
        );
        let Some(item) = self.slot(slot) else {
            return Ok(false);
        };
        if amount == 0
            || infinite_materials
            || item.components.get("minecraft:unbreakable").is_some()
            || item.components.get("!minecraft:max_damage").is_some()
            || item.components.get("!minecraft:damage").is_some()
        {
            return Ok(false);
        }
        ensure!(
            item.count == 1 && item.max_count.is_some(),
            "unresolved equipment stack"
        );
        let Tag::Compound(components) = &item.components else {
            anyhow::bail!("invalid equipment components")
        };
        let mut keys = BTreeSet::new();
        for (name, _) in components {
            ensure!(keys.insert(&name.0), "duplicate equipment component");
        }
        let default_max = ordinary_item_default_durability(item.id())
            .or_else(|| crate::equippable::vanilla_equipment(item.id()).and_then(|item| item.2));
        let maximum = match item.components.get("minecraft:max_damage") {
            Some(Tag::Int(value)) if *value > 0 => *value,
            Some(_) => anyhow::bail!("invalid equipment maximum damage"),
            None if default_max.is_some() => default_max.unwrap() as i32,
            None if item.max_count.is_some_and(|value| value > 1) => return Ok(false),
            None => anyhow::bail!("equipment maximum damage is unknown"),
        };
        let old = match item.components.get("minecraft:damage") {
            Some(Tag::Int(value)) if *value >= 0 => (*value).min(maximum),
            Some(_) => anyhow::bail!("invalid equipment damage"),
            None if default_max.is_some() => 0,
            None => anyhow::bail!("equipment damage component is unknown"),
        };
        let mut next_random = random.clone();
        let mut change = amount;
        if change > 0 {
            let (adjusted, resolved_random) =
                self.apply_enchantment_damage(item, change as f32, &next_random)?;
            next_random = resolved_random;
            change = adjusted as i32;
        }
        if change == 0 {
            *random = next_random;
            return Ok(false);
        }
        let next = old.wrapping_add(change).clamp(0, maximum);
        let mut replacement = item.clone();
        let Tag::Compound(components) = &mut replacement.components else {
            unreachable!()
        };
        if let Some((_, value)) = components
            .iter_mut()
            .find(|(name, _)| name.matches("minecraft:damage"))
        {
            *value = Tag::Int(next);
        } else {
            components.push(("minecraft:damage".into(), Tag::Int(next)));
        }
        let replacement = (next < maximum).then_some(replacement);
        let changed = self.set_slot(slot, replacement);
        *random = next_random;
        Ok(changed)
    }

    /// Stage damage to equipped armor in Java's feet-to-head order. The caller
    /// commits both the inventory and the level RNG only after damage resolves.
    pub(crate) fn damage_equipped_armor(
        &mut self,
        amount: f32,
        source: &str,
        random: &mut LegacyRandom,
        damage_tags: Option<&OxygenEnchantments>,
        item_registry: Option<&native_resources::item_registry::ItemRegistry>,
    ) -> anyhow::Result<()> {
        use anyhow::{Context, ensure};
        if amount <= 0.0 {
            return Ok(());
        }
        let points = (amount / 4.0).max(1.0) as i32;
        let mut next = self.clone();
        let mut next_random = random.clone();
        for index in (0..4).rev() {
            let Some(item) = next.armor[index].as_ref() else {
                continue;
            };
            ensure!(
                item.count == 1 && item.max_count.is_some(),
                "unresolved equipped item"
            );
            let Tag::Compound(components) = &item.components else {
                anyhow::bail!("invalid equipped item components")
            };
            let mut keys = BTreeSet::new();
            for (name, _) in components {
                ensure!(keys.insert(&name.0), "duplicate equipped item component");
            }
            if item.components.get("!minecraft:equippable").is_some() {
                continue;
            }
            let equipped = if let Some(value) = item.components.get("minecraft:equippable") {
                let Tag::Compound(fields) = value else {
                    anyhow::bail!("invalid equippable component")
                };
                let flags: Vec<_> = fields
                    .iter()
                    .filter(|(key, _)| key.matches("damage_on_hurt"))
                    .collect();
                ensure!(flags.len() <= 1, "duplicate equippable damage flag");
                match flags.first().map(|(_, value)| value) {
                    None | Some(Tag::Byte(1)) => true,
                    Some(Tag::Byte(0)) => false,
                    _ => anyhow::bail!("invalid equippable damage flag"),
                }
            } else {
                item.id() != "minecraft:elytra"
                    && crate::equippable::vanilla_equipment(item.id()).is_some()
            };
            if !equipped
                || item.components.get("minecraft:unbreakable").is_some()
                || item.components.get("!minecraft:max_damage").is_some()
                || item.components.get("!minecraft:damage").is_some()
            {
                continue;
            }
            let resistance = if let (Some(items), Some(tags)) = (item_registry, damage_tags) {
                crate::items::damage_resistant_in_world(item, items, tags, source)?
            } else {
                static FIRE: std::sync::LazyLock<Tag> = std::sync::LazyLock::new(|| {
                    Tag::Compound(vec![(
                        "types".into(),
                        Tag::String("#minecraft:is_fire".into()),
                    )])
                });
                let prototype = if item.id().starts_with("minecraft:netherite_") {
                    crate::items::DamageResistancePrototype::Component(&FIRE)
                } else if crate::equippable::vanilla_equipment(item.id()).is_some() {
                    crate::items::DamageResistancePrototype::Absent
                } else {
                    crate::items::DamageResistancePrototype::Unknown
                };
                crate::items::damage_resistant(
                    item,
                    prototype,
                    source,
                    |tag, damage| match damage_tags {
                        Some(tags) => tags.damage_type_has_tag(tag, damage),
                        None if tag == "minecraft:is_fire" => Ok(matches!(
                            damage,
                            "minecraft:lava"
                                | "minecraft:in_fire"
                                | "minecraft:on_fire"
                                | "minecraft:hot_floor"
                                | "minecraft:campfire"
                        )),
                        None => anyhow::bail!("damage type tags are unavailable"),
                    },
                    |id| match damage_tags {
                        Some(tags) => tags.has_damage_type(id),
                        None => anyhow::bail!("damage type registry is unavailable"),
                    },
                )?
            };
            if resistance.context("equipment damage resistance is unavailable")? {
                continue;
            }
            let maximum = match item.components.get("minecraft:max_damage") {
                Some(Tag::Int(value)) if *value > 0 => *value,
                Some(_) => anyhow::bail!("invalid equipment maximum damage"),
                None => match crate::equippable::vanilla_equipment(item.id())
                    .and_then(|entry| entry.2)
                    .or_else(|| ordinary_item_default_durability(item.id()))
                {
                    Some(value) => i32::try_from(value)?,
                    None => continue,
                },
            };
            let old = match item.components.get("minecraft:damage") {
                None => 0,
                Some(Tag::Int(value)) if *value >= 0 => (*value).min(maximum),
                _ => anyhow::bail!("invalid equipment damage"),
            };
            let (damage, resolved_random) =
                next.apply_enchantment_damage(item, points as f32, &next_random)?;
            next_random = resolved_random;
            let points = damage as i32;
            if points == 0 {
                continue;
            }
            let slot = &mut next.armor[index];
            let item = slot.as_mut().unwrap();
            let damage = old.wrapping_add(points).max(0);
            if damage >= maximum {
                *slot = None;
            } else if let Tag::Compound(components) = &mut item.components {
                if let Some((_, value)) = components
                    .iter_mut()
                    .find(|(name, _)| name.matches("minecraft:damage"))
                {
                    *value = Tag::Int(damage);
                } else {
                    components.push(("minecraft:damage".into(), Tag::Int(damage)));
                }
            }
            next.revision = next.revision.wrapping_add(1);
        }
        *self = next;
        *random = next_random;
        Ok(())
    }
    /// Produce a transactional repair result; no replacement means no item
    /// changed. The caller stages the RNG until the whole orb pickup succeeds.
    pub(crate) fn repair_with_experience(
        &self,
        mut amount: i32,
        random: &mut LegacyRandom,
    ) -> anyhow::Result<(i32, Option<Self>)> {
        use anyhow::{Context, ensure};
        ensure!(amount > 0, "experience orb value must be positive");
        let mut candidates = self.experience_repair_candidates()?;
        if candidates.is_empty() {
            return Ok((amount, None));
        }
        let mut next = self.clone();
        let mut changed = false;
        for _ in 0..128 {
            if candidates.is_empty() {
                return Ok((amount, changed.then_some(next)));
            }
            let index = random
                .next_int_bound(i32::try_from(candidates.len())?)
                .context("no repair candidate")? as usize;
            let slot = candidates[index];
            let registry = next
                .enchantments
                .as_ref()
                .cloned()
                .context("active enchantment registry is unavailable")?;
            let item = match slot {
                PlayerSlot::Storage(index) => next.storage.get_mut(index as usize),
                PlayerSlot::Offhand => Some(&mut next.offhand),
                PlayerSlot::Armor(index) => next.armor.get_mut(index as usize),
                _ => None,
            }
            .and_then(Option::as_mut)
            .context("repair candidate disappeared")?;
            let damage = repair_damage(item)?.context("repair candidate has no damage")?;
            let enchantments = item_enchantments(item)?;
            let (repair, _) = resolve_enchantment_effect_order(
                &enchantments,
                amount as f32,
                random,
                |id, level, value, _| {
                    let next = registry.apply_repair_with_xp(id, level, value)?;
                    Ok((next.unwrap_or(value), next.is_some()))
                },
            )?;
            let possible = (repair as i32).max(0);
            let restored = possible.min(damage);
            let Tag::Compound(components) = &mut item.components else {
                anyhow::bail!("item components are invalid")
            };
            let (_, field) = components
                .iter_mut()
                .find(|(name, _)| name.matches("minecraft:damage"))
                .context("repair damage component is missing")?;
            let new_damage = damage - restored;
            if *field != Tag::Int(new_damage) {
                *field = Tag::Int(new_damage);
                next.revision = next.revision.wrapping_add(1);
                changed = true;
            }
            if restored <= 0 {
                return Ok((0, changed.then_some(next)));
            }
            amount = amount.wrapping_sub(restored.wrapping_mul(amount) / possible);
            if amount <= 0 {
                return Ok((0, changed.then_some(next)));
            }
            candidates = next.experience_repair_candidates()?;
        }
        anyhow::bail!("repair-with-XP effects did not converge")
    }

    fn experience_repair_candidates(&self) -> anyhow::Result<Vec<PlayerSlot>> {
        use anyhow::Context;
        let slots = [
            (PlayerSlot::Storage(self.selected), EquipmentSlot::Mainhand),
            (PlayerSlot::Offhand, EquipmentSlot::Offhand),
            (PlayerSlot::Armor(3), EquipmentSlot::Feet),
            (PlayerSlot::Armor(2), EquipmentSlot::Legs),
            (PlayerSlot::Armor(1), EquipmentSlot::Chest),
            (PlayerSlot::Armor(0), EquipmentSlot::Head),
        ];
        let mut candidates = Vec::new();
        for (slot, equipped) in slots {
            let Some(item) = self.slot(slot) else {
                continue;
            };
            anyhow::ensure!(item.max_count.is_some(), "unresolved equipped item");
            let enchantments = item_enchantments(item)?;
            if enchantments.is_empty() {
                continue;
            }
            if repair_damage(item)?.is_none() {
                continue;
            }
            let registry = self
                .enchantments
                .as_ref()
                .context("active enchantment registry is unavailable")?;
            for (id, _) in enchantments {
                if registry.repairs_with_xp(&id, equipped)? {
                    // Java adds one entry per matching enchantment.
                    candidates.push(slot);
                }
            }
        }
        Ok(candidates)
    }
    /// Java creates a fresh inventory on death, copying the old slots only
    /// for keep-inventory or spectator players. Recipe-book data is separate.
    pub(crate) fn reset_after_death(&mut self, keep_inventory: bool) {
        if !keep_inventory {
            self.storage.fill(None);
            self.armor.fill(None);
            self.offhand = None;
            self.selected = 0;
        }
        self.crafting.fill(None);
        self.craft_result = None;
        self.craft_remainder_source = None;
        self.cursor = None;
        self.menu = None;
        self.ghost_recipe = None;
        self.pointer = None;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn set_enchantments(&mut self, enchantments: Arc<OxygenEnchantments>) {
        self.enchantments = Some(enchantments);
    }

    fn can_take_equipment(&self, item: Option<&ItemStack>, creative: bool) -> bool {
        let Some(item) = item else { return true };
        if creative {
            return true;
        }
        let Some(enchantments) = item.components.get("minecraft:enchantments") else {
            return true;
        };
        let Tag::Compound(entries) = enchantments else {
            return false;
        };
        entries.iter().all(|(name, level)| {
            let Some(registry) = &self.enchantments else {
                return false;
            };
            let Ok(name) = String::from_utf16(&name.0) else {
                return false;
            };
            let Ok(id) = ResourceId::parse(&name) else {
                return false;
            };
            level
                .as_java_int()
                .is_some_and(|value| (1..=255).contains(&value))
                && registry
                    .prevents_armor_change(&id)
                    .is_ok_and(|prevent| !prevent)
        })
    }

    fn armor_can_accept(&self, index: u8, item: &ItemStack) -> bool {
        armor_slot(index).is_some_and(|slot| crate::equippable::player_can_equip(item, slot))
    }

    /// Temporary demo inventory. The saved-world path must load actual player data.
    pub fn demo() -> Self {
        let mut inventory = Self::default();
        for (index, id) in ["minecraft:grass_block", "minecraft:dirt", "minecraft:stone"]
            .into_iter()
            .enumerate()
        {
            inventory.storage[index] = ItemStack::new(id.into(), 64, 64, Tag::Compound(vec![]));
        }
        inventory
    }

    pub fn slot(&self, slot: PlayerSlot) -> Option<&ItemStack> {
        match slot {
            PlayerSlot::Storage(index) => self.storage.get(index as usize)?.as_ref(),
            PlayerSlot::Crafting(index) if (index as usize) < self.crafting_len() => {
                self.crafting.get(index as usize)?.as_ref()
            }
            PlayerSlot::Crafting(_) => None,
            PlayerSlot::CraftResult => self.craft_result.as_ref(),
            PlayerSlot::Armor(index) => self.armor.get(index as usize)?.as_ref(),
            PlayerSlot::Offhand => self.offhand.as_ref(),
            PlayerSlot::Chest(index) if matches!(self.menu, Some(InventoryMenu::Chest { .. })) => {
                self.chest.as_ref()?.slots.get(index as usize)?.as_ref()
            }
            PlayerSlot::Chest(_) => None,
        }
    }

    pub fn cursor(&self) -> Option<&ItemStack> {
        self.cursor.as_ref()
    }

    /// Temporary container state cannot be represented in a saved player inventory.
    pub fn ready_for_player_save(&self) -> bool {
        self.menu.is_none()
            && self.cursor.is_none()
            && self.crafting.iter().all(Option::is_none)
            && self.craft_result.is_none()
            && self.pointer.is_none()
            && self.chest.is_none()
    }
    pub fn selected(&self) -> u8 {
        self.selected
    }
    pub fn is_open(&self) -> bool {
        self.menu.is_some()
    }
    pub fn menu(&self) -> Option<InventoryMenu> {
        self.menu
    }
    pub fn recipe_book(&self) -> &RecipeBookState {
        &self.recipe_book
    }
    pub fn set_recipe_book(&mut self, book: RecipeBookState) {
        if *self.recipe_book != book {
            self.recipe_book = Arc::new(book);
            self.revision = self.revision.wrapping_add(1);
        }
    }
    pub fn set_recipe_book_settings(&mut self, open: bool, filtering: bool) {
        if self.recipe_book.open != open || self.recipe_book.filtering != filtering {
            let book = Arc::make_mut(&mut self.recipe_book);
            book.open = open;
            book.filtering = filtering;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Determine supported inventory-change advancement rewards for changed slots.
    pub fn changed_recipe_unlocks(
        &self,
        before: &Self,
        recipes: &CraftingRecipes,
    ) -> BTreeSet<ResourceId> {
        let changed = self
            .storage
            .iter()
            .zip(&before.storage)
            .chain(std::iter::once((&self.offhand, &before.offhand)))
            .filter_map(|(after, previous)| {
                (after != previous).then_some(after.as_ref()).flatten()
            });
        changed
            .flat_map(|item| recipes.unlocked_by_item(item.id()).iter())
            .filter(|id| !self.recipe_book.known.contains(*id))
            .cloned()
            .collect()
    }

    pub fn unlock_recipes(&mut self, additions: BTreeSet<ResourceId>) {
        let mut updated = false;
        let book = Arc::make_mut(&mut self.recipe_book);
        for id in additions {
            if book.known.insert(id.clone()) {
                book.highlighted.insert(id);
                updated = true;
            }
        }
        if updated {
            self.revision = self.revision.wrapping_add(1);
        }
    }
    pub fn ghost_recipe(&self) -> Option<&ResourceId> {
        self.ghost_recipe.as_ref()
    }
    pub fn clear_ghost_recipe(&mut self) {
        if self.ghost_recipe.take().is_some() {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Java counts usable non-equipment inventory and crafting stacks, with
    /// each stack capped at its own maximum when checking recipe availability.
    pub fn recipe_book_available(&self) -> Vec<(&str, u32)> {
        self.storage
            .iter()
            .chain(&self.crafting[..self.crafting_len()])
            .flatten()
            .filter(|item| recipe_book_usable(item))
            .map(|item| {
                (
                    item.id(),
                    item.count.min(item.max_count.expect("usable stack")),
                )
            })
            .collect()
    }

    /// Begin a pointer gesture. An empty cursor performs the normal click at
    /// press time; a carried stack waits until release or a quick-craft drag.
    pub(crate) fn pointer_press(
        &mut self,
        target: InventoryPointerTarget,
        button: ClickButton,
    ) -> bool {
        if !self.is_open() {
            return false;
        }
        let immediate = self.cursor.is_none() && target != InventoryPointerTarget::Background;
        let mode = if immediate {
            PointerMode::SuppressRelease
        } else if target == InventoryPointerTarget::Background {
            PointerMode::ReleaseOnly
        } else {
            PointerMode::Tracking
        };
        self.pointer = Some(PointerGesture {
            button,
            mode,
            slots: Vec::new(),
        });
        self.revision = self.revision.wrapping_add(1);
        immediate
    }

    fn quick_slot_compatible(&self, slot: PlayerSlot, carried: &ItemStack) -> bool {
        let valid = match slot {
            PlayerSlot::Storage(index) => index < 36,
            PlayerSlot::Crafting(index) => usize::from(index) < self.crafting_len(),
            PlayerSlot::Offhand => matches!(self.menu, Some(InventoryMenu::Player)),
            PlayerSlot::Armor(index) => {
                matches!(self.menu, Some(InventoryMenu::Player))
                    && self.armor_can_accept(index, carried)
            }
            PlayerSlot::CraftResult => false,
            PlayerSlot::Chest(index) => {
                matches!(self.menu, Some(InventoryMenu::Chest { .. }))
                    && self
                        .chest
                        .as_ref()
                        .is_some_and(|chest| usize::from(index) < chest.slots.len())
            }
        };
        if !valid || !basic_pickup_supported(carried) {
            return false;
        }
        let Some(max) = carried.max_count else {
            return false;
        };
        self.slot(slot).is_none_or(|item| {
            basic_pickup_supported(item)
                && item.same_item_and_components(carried)
                && item.count <= max
        })
    }

    pub(crate) fn pointer_visit(&mut self, slot: PlayerSlot) {
        let Some(pointer) = &self.pointer else { return };
        let Some(carried) = &self.cursor else { return };
        if pointer.mode != PointerMode::Tracking
            || pointer.slots.contains(&slot)
            || pointer.slots.len() >= carried.count as usize
            || !self.quick_slot_compatible(slot, carried)
        {
            return;
        }
        self.pointer
            .as_mut()
            .expect("checked pointer")
            .slots
            .push(slot);
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn pointer_cancel(&mut self) {
        if self.pointer.take().is_some() {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(crate) fn pointer_release(&mut self, button: ClickButton) -> PointerRelease {
        let Some(pointer) = self.pointer.take() else {
            return PointerRelease::None;
        };
        self.revision = self.revision.wrapping_add(1);
        if pointer.button != button || pointer.mode == PointerMode::SuppressRelease {
            return PointerRelease::None;
        }
        if pointer.mode == PointerMode::ReleaseOnly || pointer.slots.is_empty() {
            return PointerRelease::Click;
        }
        if pointer.slots.len() == 1 {
            return PointerRelease::Slot(pointer.slots[0]);
        }
        let Some(carried) = self.cursor.clone() else {
            return PointerRelease::None;
        };
        if !basic_pickup_supported(&carried) || pointer.slots.len() > carried.count as usize {
            return PointerRelease::None;
        }
        let per_slot = quick_craft_amount(&carried, pointer.slots.len(), button);
        let mut remaining = carried.count;
        let mut crafting = false;
        for slot in pointer.slots {
            crafting |= matches!(slot, PlayerSlot::Crafting(_));
            if !self.quick_slot_compatible(slot, &carried) {
                continue;
            }
            let before = self.slot(slot).map_or(0, ItemStack::count);
            let limit = if matches!(slot, PlayerSlot::Armor(_)) {
                1
            } else {
                carried.max_count.unwrap()
            };
            let after = before.saturating_add(per_slot).min(limit);
            remaining -= after - before;
            let mut item = carried.clone();
            item.count = after;
            *self.mutable_slot(slot).expect("compatible slot") = Some(item);
        }
        self.cursor = if remaining == 0 {
            None
        } else {
            let mut item = carried;
            item.count = remaining;
            Some(item)
        };
        PointerRelease::Distributed { crafting }
    }

    pub fn quick_craft_preview(&self) -> Option<QuickCraftPreview> {
        let pointer = self.pointer.as_ref()?;
        let carried = self.cursor.as_ref()?;
        if pointer.mode != PointerMode::Tracking || pointer.slots.is_empty() {
            return None;
        }
        if pointer.slots.len() == 1 {
            return Some(QuickCraftPreview {
                slots: vec![QuickCraftSlotPreview {
                    slot: pointer.slots[0],
                    item: None,
                    capped: false,
                }],
                carried: Some(carried.clone()),
                exhausted: false,
            });
        }
        let per_slot = quick_craft_amount(carried, pointer.slots.len(), pointer.button);
        let mut remaining = carried.count;
        let mut slots = Vec::with_capacity(pointer.slots.len());
        for &slot in &pointer.slots {
            if !self.quick_slot_compatible(slot, carried) {
                continue;
            }
            let before = self.slot(slot).map_or(0, ItemStack::count);
            let uncapped = before.saturating_add(per_slot);
            let limit = if matches!(slot, PlayerSlot::Armor(_)) {
                1
            } else {
                carried.max_count?
            };
            let after = uncapped.min(limit);
            remaining = remaining.saturating_sub(after - before);
            let mut item = carried.clone();
            item.count = after;
            slots.push(QuickCraftSlotPreview {
                slot,
                item: Some(item),
                capped: uncapped > after,
            });
        }
        let exhausted = remaining == 0;
        let carried = (!exhausted).then(|| {
            let mut item = carried.clone();
            item.count = remaining;
            item
        });
        Some(QuickCraftPreview {
            slots,
            carried,
            exhausted,
        })
    }
    fn crafting_width(&self) -> usize {
        if matches!(self.menu, Some(InventoryMenu::CraftingTable { .. })) {
            3
        } else {
            2
        }
    }
    fn crafting_len(&self) -> usize {
        if matches!(self.menu, Some(InventoryMenu::Chest { .. })) {
            0
        } else {
            self.crafting_width().pow(2)
        }
    }
    /// Open a chest whose contents have been loaded by the session. A closed
    /// chest must be taken by its owner before another one can be opened.
    pub fn open_chest(&mut self, position: IVec3, slots: [Option<ItemStack>; 27]) -> bool {
        self.open_chest_slots(position, None, Vec::from(slots))
    }
    /// A double chest presents the right half first, followed by the left half.
    pub fn open_double_chest(
        &mut self,
        right: IVec3,
        left: IVec3,
        right_slots: [Option<ItemStack>; 27],
        left_slots: [Option<ItemStack>; 27],
    ) -> bool {
        if right == left {
            return false;
        }
        let mut slots = Vec::from(right_slots);
        slots.extend(left_slots);
        self.open_chest_slots(right, Some(left), slots)
    }
    fn open_chest_slots(
        &mut self,
        position: IVec3,
        other: Option<IVec3>,
        slots: Vec<Option<ItemStack>>,
    ) -> bool {
        if self.is_open()
            || self.chest.is_some()
            || self.cursor.is_some()
            || self.crafting.iter().any(Option::is_some)
        {
            return false;
        }
        self.chest = Some(ChestInventory {
            position,
            other,
            slots,
            title: None,
            title_component: None,
        });
        self.menu = Some(InventoryMenu::Chest { position, other });
        self.revision = self.revision.wrapping_add(1);
        true
    }
    /// The selected saved chest name, if its text component is supported.
    pub fn chest_title(&self) -> Option<&str> {
        if !matches!(self.menu, Some(InventoryMenu::Chest { .. })) {
            return None;
        }
        self.chest.as_ref()?.title.as_deref()
    }

    pub fn chest_title_component(&self) -> Option<&Tag> {
        if !matches!(self.menu, Some(InventoryMenu::Chest { .. })) {
            return None;
        }
        self.chest.as_ref()?.title_component.as_deref()
    }

    pub(crate) fn set_chest_title(&mut self, title: Option<Tag>) {
        if let Some(chest) = &mut self.chest {
            chest.title = match &title {
                Some(Tag::String(value)) => String::from_utf16(&value.0).ok(),
                _ => None,
            };
            chest.title_component = title.map(Arc::new);
            self.revision = self.revision.wrapping_add(1);
        }
    }
    /// Return the chest to the session after closing, including on death.
    pub fn has_closed_chest(&self) -> bool {
        !self.is_open() && self.chest.is_some()
    }
    pub fn take_closed_chest(&mut self) -> Option<(IVec3, Option<IVec3>, Vec<Option<ItemStack>>)> {
        if !self.has_closed_chest() {
            return None;
        }
        let chest = self.chest.take()?;
        self.revision = self.revision.wrapping_add(1);
        Some((chest.position, chest.other, chest.slots))
    }
    pub fn open_crafting_table(&mut self, position: IVec3) -> bool {
        if self.is_open()
            || self.chest.is_some()
            || self.cursor.is_some()
            || self.crafting.iter().any(Option::is_some)
        {
            return false;
        }
        self.menu = Some(InventoryMenu::CraftingTable { position });
        self.revision = self.revision.wrapping_add(1);
        true
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn select(&mut self, index: u8) -> bool {
        if index >= 9 || self.selected == index {
            return false;
        }
        self.selected = index;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Select a matching stack, or create the picked stack in creative mode.
    /// Unknown saved components are left untouched when they could affect the choice.
    pub fn pick_item(&mut self, item: ItemStack, creative: bool) -> bool {
        if self.is_open() || item.max_count.is_none() {
            return false;
        }
        let mut found = None;
        for (index, stack) in self.storage.iter().enumerate() {
            if let Some(stack) = stack
                && stack.id == item.id
            {
                if stack.max_count.is_none() {
                    return false;
                }
                if stack.same_item_and_components(&item) {
                    found = Some(index);
                    break;
                }
            }
        }
        if let Some(index) = found
            && index < 9
        {
            return self.select(index as u8);
        }
        if found.is_none() && !creative {
            return false;
        }
        let indices = (0..9).map(|offset| (self.selected as usize + offset) % 9);
        let target = if let Some(empty) = indices.clone().find(|&i| self.storage[i].is_none()) {
            empty
        } else {
            let mut target = self.selected as usize;
            for index in indices {
                let stack = self.storage[index].as_ref().unwrap();
                if stack.max_count.is_none() {
                    return false;
                }
                match item_enchantments(stack) {
                    Ok(enchantments) if enchantments.is_empty() => {
                        target = index;
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
            target
        };
        self.selected = target as u8;
        if let Some(index) = found {
            self.storage.swap(target, index);
        } else {
            if self.storage[target].is_some()
                && let Some(free) = self.storage.iter().position(Option::is_none)
            {
                self.storage[free] = self.storage[target].take();
            }
            self.storage[target] = Some(item);
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Exchange the selected hotbar stack and offhand outside a container.
    /// No item components need to be interpreted for this operation.
    pub fn swap_hands(&mut self) -> bool {
        if self.is_open()
            || (self.storage[self.selected as usize].is_none() && self.offhand.is_none())
        {
            return false;
        }
        std::mem::swap(&mut self.storage[self.selected as usize], &mut self.offhand);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    fn mutable_slot(&mut self, slot: PlayerSlot) -> Option<&mut Option<ItemStack>> {
        let crafting_len = self.crafting_len();
        match slot {
            PlayerSlot::Storage(index) => self.storage.get_mut(index as usize),
            PlayerSlot::Crafting(index) if (index as usize) < crafting_len => {
                self.crafting.get_mut(index as usize)
            }
            PlayerSlot::Crafting(_) => None,
            PlayerSlot::Offhand => Some(&mut self.offhand),
            PlayerSlot::Armor(index) if matches!(self.menu, Some(InventoryMenu::Player)) => {
                self.armor.get_mut(index as usize)
            }
            PlayerSlot::Armor(_) | PlayerSlot::CraftResult => None,
            PlayerSlot::Chest(index) if matches!(self.menu, Some(InventoryMenu::Chest { .. })) => {
                self.chest.as_mut()?.slots.get_mut(index as usize)
            }
            PlayerSlot::Chest(_) => None,
        }
    }

    /// Apply a hotbar number or offhand key to a hovered player-inventory
    /// slot. Overflow is returned to the session for spawning as item entities.
    /// Item-specific overflow rules remain limited to known stack behavior.
    pub fn swap_slot(
        &mut self,
        source: PlayerSlot,
        target: PlayerSlot,
        creative: bool,
        recipes: Option<&CraftingRecipes>,
    ) -> Option<Vec<ItemStack>> {
        if !self.is_open()
            || self.cursor.is_some()
            || !matches!(target, PlayerSlot::Storage(0..=8) | PlayerSlot::Offhand)
        {
            return None;
        }
        if matches!(source, PlayerSlot::Crafting(_) | PlayerSlot::CraftResult) {
            self.clear_ghost_recipe();
        }
        if source == target {
            let item = self.slot(source)?;
            let limit = item.max_count?;
            if item.count <= limit || !ordinary_return_supported(item) {
                return None;
            }
            // Java's menu splits an oversized stack even when the clicked slot
            // and the selected hotbar/offhand slot refer to the same storage.
            let mut remainder = self.mutable_slot(source)?.take()?;
            let mut placed = remainder.clone();
            placed.count = limit;
            remainder.count -= limit;
            *self.mutable_slot(source)? = Some(placed);
            let dropped = self
                .insert_returned(remainder)
                .filter(|_| !creative)
                .into_iter()
                .collect();
            self.revision = self.revision.wrapping_add(1);
            return Some(dropped);
        }
        // ResultSlot only allows taking its output into an empty target and
        // invokes crafting callbacks; supported recipes already have a handler.
        if source == PlayerSlot::CraftResult {
            if self.slot(target).is_some() {
                return None;
            }
            let recipes = recipes?;
            self.refresh_crafting(recipes);
            let output = self.craft_result.clone()?;
            *self.mutable_slot(target)? = Some(output);
            return Some(self.consume_crafting_ingredients(recipes, creative));
        }
        if let PlayerSlot::Armor(index) = source
            && (!matches!(self.menu, Some(InventoryMenu::Player))
                || armor_slot(index).is_none()
                || !self.can_take_equipment(self.slot(source), creative)
                || self.slot(target).is_some_and(|item| {
                    !basic_pickup_supported(item) || !self.armor_can_accept(index, item)
                }))
        {
            return None;
        }
        // Reject malformed indices before moving either stack.
        if !matches!(source, PlayerSlot::Storage(0..=35) | PlayerSlot::Offhand)
            && !matches!(source, PlayerSlot::Crafting(index) if (index as usize) < self.crafting_len())
            && !matches!(source, PlayerSlot::Armor(0..=3))
            && !(matches!(self.menu, Some(InventoryMenu::Chest { .. }))
                && matches!(source, PlayerSlot::Chest(index) if self.chest.as_ref().is_some_and(|chest| usize::from(index) < chest.slots.len())))
        {
            return None;
        }
        let incoming = self.slot(target);
        let outgoing = self.slot(source);
        if matches!(self.menu, Some(InventoryMenu::CraftingTable { .. }))
            && matches!(source, PlayerSlot::Crafting(_))
            && incoming.is_some_and(|item| !ordinary_return_supported(item))
        {
            return None;
        }
        if incoming.is_none() && outgoing.is_none() {
            return None;
        }
        let limit = match incoming {
            Some(item) if item.count == 1 && item.max_count.is_none() => 1,
            Some(item) => item.max_count?,
            None => 99,
        };
        let limit = if matches!(source, PlayerSlot::Armor(_)) {
            limit.min(1)
        } else {
            limit
        };
        let split = incoming.is_some_and(|item| item.count > limit);
        // Inventory.add has item-dependent behavior. Until those components
        // are resolved, don't risk discarding or misplacing overflow.
        if split && outgoing.is_some_and(|item| !basic_pickup_supported(item)) {
            return None;
        }
        let mut incoming = self.mutable_slot(target)?.take();
        let outgoing = self.mutable_slot(source)?.take();
        let mut dropped = Vec::new();
        if split {
            let remainder = incoming.as_mut().expect("split stack exists");
            let mut placed = remainder.clone();
            placed.count = limit;
            remainder.count -= limit;
            *self.mutable_slot(source)? = Some(placed);
            *self.mutable_slot(target)? = incoming;
            if let Some(item) = outgoing
                && let Some(remainder) = self.insert_returned(item)
                && !creative
            {
                dropped.push(remainder);
            }
        } else {
            *self.mutable_slot(source)? = incoming;
            *self.mutable_slot(target)? = outgoing;
        }
        self.revision = self.revision.wrapping_add(1);
        if matches!(source, PlayerSlot::Crafting(_))
            && let Some(recipes) = recipes
        {
            self.refresh_crafting(recipes);
        }
        Some(dropped)
    }

    /// Consume the selected item after a successful survival placement.
    pub fn consume_selected(&mut self) -> bool {
        self.consume_held(PlayerSlot::Storage(self.selected))
    }

    /// Damage one supported ordinary tool, preserving its other components.
    #[cfg(test)]
    pub(crate) fn damage_selected_tool(&mut self, amount: u32, random: &mut LegacyRandom) -> bool {
        self.damage_held_tool(PlayerSlot::Storage(self.selected), amount, random)
    }

    /// Damage the selected main-hand or offhand tool after a successful use.
    pub(crate) fn damage_held_tool(
        &mut self,
        hand: PlayerSlot,
        amount: u32,
        random: &mut LegacyRandom,
    ) -> bool {
        if amount == 0 {
            return false;
        }
        if !matches!(hand, PlayerSlot::Offhand)
            && !matches!(hand, PlayerSlot::Storage(index) if index == self.selected)
        {
            return false;
        }
        let Some(item) = self.slot(hand) else {
            return false;
        };
        if item.count != 1 || !ordinary_return_supported(item) {
            return false;
        }
        let Ok((damage, next_random)) = self.apply_enchantment_damage(item, amount as f32, random)
        else {
            return false;
        };
        let amount = damage as i32;
        *random = next_random;
        if amount == 0 {
            return false;
        }
        let slot = match hand {
            PlayerSlot::Storage(index) if index == self.selected => {
                &mut self.storage[index as usize]
            }
            PlayerSlot::Offhand => &mut self.offhand,
            _ => return false,
        };
        let Some(item) = slot.as_mut() else {
            return false;
        };
        let Some(maximum) = ordinary_item_default_durability(item.id()) else {
            return false;
        };
        if item.count != 1 || !ordinary_return_supported(item) {
            return false;
        }
        let damage = item
            .components
            .get("minecraft:damage")
            .and_then(Tag::as_java_int)
            .unwrap_or(0) as i64;
        let next = (damage + i64::from(amount)).max(0);
        if next >= i64::from(maximum) {
            *slot = None;
        } else if let Tag::Compound(components) = &mut item.components {
            if let Some((_, value)) = components
                .iter_mut()
                .find(|(name, _)| name.matches("minecraft:damage"))
            {
                *value = Tag::Int(next as i32);
            } else {
                components.push(("minecraft:damage".into(), Tag::Int(next as i32)));
            }
        } else {
            return false;
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Consume the item in the hand that performed a successful placement.
    pub fn consume_held(&mut self, hand: PlayerSlot) -> bool {
        let slot = match hand {
            PlayerSlot::Storage(index) if index == self.selected => {
                &mut self.storage[index as usize]
            }
            PlayerSlot::Offhand => &mut self.offhand,
            _ => return false,
        };
        let Some(item) = slot.as_mut() else {
            return false;
        };
        if item.max_count.is_none() {
            return false;
        }
        item.count -= 1;
        if item.count == 0 {
            *slot = None;
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Apply a compass's use on a lodestone. The outer option indicates that
    /// the interaction was handled; the inner option is an overflow drop.
    pub fn bind_lodestone_compass(
        &mut self,
        hand: PlayerSlot,
        tracker: &crate::lodestone::Tracker,
        creative: bool,
    ) -> Option<Option<ItemStack>> {
        if !matches!(hand, PlayerSlot::Offhand) && hand != PlayerSlot::Storage(self.selected) {
            return None;
        }
        let source = self.slot(hand)?;
        if source.id != "minecraft:compass" || !ordinary_return_supported(source) {
            return None;
        }
        let mut linked = source.with_count(1)?;
        let Tag::Compound(components) = &mut linked.components else {
            return None;
        };
        components.retain(|(name, _)| {
            !name.matches("minecraft:lodestone_tracker")
                && !name.matches("!minecraft:lodestone_tracker")
        });
        components.push(("minecraft:lodestone_tracker".into(), tracker.to_nbt()));
        if !creative && source.count == 1 {
            self.set_slot(hand, Some(linked));
            return Some(None);
        }
        if !creative && !self.consume_held(hand) {
            return None;
        }
        let mut remainder = Some(linked);
        self.pickup_stack(&mut remainder, creative);
        Some(remainder)
    }

    /// Apply the inventory portion of filling an empty bucket. An overflow is
    /// returned for the caller to drop after the world mutation succeeds.
    pub(crate) fn fill_bucket(
        &mut self,
        hand: PlayerSlot,
        result: &str,
        creative: bool,
    ) -> Option<Option<ItemStack>> {
        if hand != PlayerSlot::Offhand && hand != PlayerSlot::Storage(self.selected) {
            return None;
        }
        let source = self.slot(hand)?;
        if source.id != "minecraft:bucket" || !ordinary_return_supported(source) {
            return None;
        }
        let filled = ItemStack::new(result.to_owned(), 1, 1, Tag::Compound(vec![]))?;
        self.fill_container(hand, filled, creative)
    }

    pub(crate) fn fill_bottle(
        &mut self,
        hand: PlayerSlot,
        creative: bool,
    ) -> Option<Option<ItemStack>> {
        if hand != PlayerSlot::Offhand && hand != PlayerSlot::Storage(self.selected) {
            return None;
        }
        let source = self.slot(hand)?;
        if source.id != "minecraft:glass_bottle" || !ordinary_return_supported(source) {
            return None;
        }
        let filled = ItemStack::new(
            "minecraft:potion".into(),
            1,
            1,
            Tag::Compound(vec![(
                "minecraft:potion_contents".into(),
                Tag::Compound(vec![(
                    "potion".into(),
                    Tag::String("minecraft:water".into()),
                )]),
            )]),
        )?;
        self.fill_container(hand, filled, creative)
    }

    pub(crate) fn empty_water_bottle(
        &mut self,
        hand: PlayerSlot,
        creative: bool,
    ) -> Option<Option<ItemStack>> {
        if hand != PlayerSlot::Offhand && hand != PlayerSlot::Storage(self.selected) {
            return None;
        }
        let source = self.slot(hand)?;
        if source.id != "minecraft:potion"
            || !ordinary_return_supported(source)
            || !crate::survival::is_plain_water_potion(&source.components)
        {
            return None;
        }
        let filled = ItemStack::new(
            "minecraft:glass_bottle".into(),
            1,
            64,
            Tag::Compound(vec![]),
        )?;
        self.fill_container(hand, filled, creative)
    }

    pub(crate) fn empty_bucket_into_cauldron(
        &mut self,
        hand: PlayerSlot,
        creative: bool,
    ) -> Option<Option<ItemStack>> {
        if hand != PlayerSlot::Offhand && hand != PlayerSlot::Storage(self.selected) {
            return None;
        }
        let source = self.slot(hand)?;
        if !matches!(
            source.id.as_str(),
            "minecraft:water_bucket" | "minecraft:lava_bucket"
        ) || !ordinary_return_supported(source)
        {
            return None;
        }
        let result = ItemStack::new("minecraft:bucket".into(), 1, 16, Tag::Compound(vec![]))?;
        self.fill_container(hand, result, creative)
    }

    /// Cauldron cleaning changes only the dye component on the held stack.
    pub(crate) fn clean_dyed_held(&mut self, hand: PlayerSlot) -> bool {
        if hand != PlayerSlot::Offhand && hand != PlayerSlot::Storage(self.selected) {
            return false;
        }
        let Some(source) = self.slot(hand) else {
            return false;
        };
        if source.max_count.is_none()
            || crate::equippable::saved_inventory_max(source.id(), &source.components)
                != source.max_count
            || !max_component_consistent(source)
        {
            return false;
        }
        let mut result = source.clone();
        let Tag::Compound(fields) = &mut result.components else {
            return false;
        };
        if fields
            .iter()
            .any(|(name, _)| name.matches("!minecraft:dyed_color"))
            || fields
                .iter()
                .filter(|(name, _)| name.matches("minecraft:dyed_color"))
                .count()
                != 1
            || !fields.iter().any(|(name, value)| {
                name.matches("minecraft:dyed_color") && value.as_java_int().is_some()
            })
        {
            return false;
        }
        fields.retain(|(name, _)| !name.matches("minecraft:dyed_color"));
        self.set_slot(hand, Some(result))
    }

    /// Remove the last banner layer, returning a separate item for a stack.
    pub(crate) fn clean_banner_held(
        &mut self,
        hand: PlayerSlot,
        creative: bool,
    ) -> Option<Option<ItemStack>> {
        if hand != PlayerSlot::Offhand && hand != PlayerSlot::Storage(self.selected) {
            return None;
        }
        let source = self.slot(hand)?;
        if !is_banner_item(source.id()) || !ordinary_return_supported(source) {
            return None;
        }
        let mut cleaned = source.with_count(1)?;
        let Tag::Compound(fields) = &mut cleaned.components else {
            return None;
        };
        let (_, Tag::List { values, .. }) = fields
            .iter_mut()
            .find(|(name, _)| name.matches("minecraft:banner_patterns"))?
        else {
            return None;
        };
        values.pop()?;
        if values.is_empty() {
            fields.retain(|(name, _)| !name.matches("minecraft:banner_patterns"));
        }
        if !creative && source.count == 1 {
            self.set_slot(hand, Some(cleaned));
            return Some(None);
        }
        if !creative && !self.consume_held(hand) {
            return None;
        }
        let mut remainder = Some(cleaned);
        self.pickup_stack(&mut remainder, creative);
        Some(remainder)
    }

    fn fill_container(
        &mut self,
        hand: PlayerSlot,
        filled: ItemStack,
        creative: bool,
    ) -> Option<Option<ItemStack>> {
        if creative {
            let already_owned = self
                .storage
                .iter()
                .chain(self.armor.iter())
                .chain(std::iter::once(&self.offhand))
                .flatten()
                .any(|item| item.same_item_and_components(&filled));
            if !already_owned {
                let mut remainder = Some(filled);
                self.pickup_stack(&mut remainder, true);
            }
            return Some(None);
        }
        if self.slot(hand)?.count == 1 {
            self.set_slot(hand, Some(filled));
            return Some(None);
        }
        if !self.consume_held(hand) {
            return None;
        }
        let mut remainder = Some(filled);
        self.pickup_stack(&mut remainder, false);
        Some(remainder)
    }

    /// Java replaces the whole held stack with a fresh bucket after emptying.
    pub(crate) fn empty_bucket(&mut self, hand: PlayerSlot, creative: bool) -> bool {
        if hand != PlayerSlot::Offhand && hand != PlayerSlot::Storage(self.selected) {
            return false;
        }
        let Some(item) = self.slot(hand) else {
            return false;
        };
        if !matches!(
            item.id(),
            "minecraft:water_bucket" | "minecraft:lava_bucket"
        ) || !ordinary_return_supported(item)
        {
            return false;
        }
        if !creative {
            self.set_slot(
                hand,
                ItemStack::new("minecraft:bucket".into(), 1, 16, Tag::Compound(vec![])),
            );
        }
        true
    }

    /// Add a supported dropped stack using Java's selected-slot, offhand,
    /// other-stack, then empty-slot order. The remainder stays in `source`.
    pub fn pickup_stack(&mut self, source: &mut Option<ItemStack>, creative: bool) -> bool {
        self.pickup_stack_with_transfer(source, creative).0
    }

    /// Return Java's success flag and the amount actually inserted. Creative
    /// mode can clear a remainder without inserting it into the inventory.
    pub(crate) fn pickup_stack_with_transfer(
        &mut self,
        source: &mut Option<ItemStack>,
        creative: bool,
    ) -> (bool, u32) {
        let Some(mut item) = source.take() else {
            return (false, 0);
        };
        if !basic_pickup_supported(&item) {
            *source = Some(item);
            return (false, 0);
        }
        let original = item.count;
        let max = item.max_count.expect("resolved stack");
        loop {
            let has_room = |existing: &ItemStack| {
                existing.same_item_and_components(&item) && existing.count < max
            };
            let selected = self.selected as usize;
            let target = if self.storage[selected].as_ref().is_some_and(has_room) {
                Some(&mut self.storage[selected])
            } else if self.offhand.as_ref().is_some_and(has_room) {
                Some(&mut self.offhand)
            } else if let Some(index) = self
                .storage
                .iter()
                .position(|stack| stack.as_ref().is_some_and(has_room))
            {
                Some(&mut self.storage[index])
            } else if let Some(index) = self.storage.iter().position(Option::is_none) {
                Some(&mut self.storage[index])
            } else {
                None
            };
            let Some(target) = target else {
                break;
            };
            let amount = match target {
                Some(existing) => {
                    let amount = item.count.min(max - existing.count);
                    existing.count += amount;
                    amount
                }
                None => {
                    let amount = item.count.min(max);
                    let mut placed = item.clone();
                    placed.count = amount;
                    *target = Some(placed);
                    amount
                }
            };
            item.count -= amount;
            if item.count == 0 {
                break;
            }
        }
        let transferred = original - item.count;
        if transferred > 0 {
            self.revision = self.revision.wrapping_add(1);
        }
        let success = item.count == 0 || creative;
        if creative {
            item.count = 0;
        }
        *source = (item.count != 0).then_some(item);
        (success, transferred)
    }

    /// Toggle without an item-entity sink. A close that needs drops is refused.
    pub fn toggle(&mut self) -> bool {
        let mut next = self.clone();
        let Some(drops) = next.toggle_with_drops() else {
            return false;
        };
        if !drops.is_empty() {
            return false;
        }
        *self = next;
        true
    }

    /// Close by returning the cursor and crafting grid in order. Any overflow
    /// is returned to the session so it can be spawned as item entities.
    pub fn toggle_with_drops(&mut self) -> Option<Vec<ItemStack>> {
        if !self.is_open() {
            if self.chest.is_some() {
                return None;
            }
            self.menu = Some(InventoryMenu::Player);
            self.revision = self.revision.wrapping_add(1);
            return Some(Vec::new());
        }
        let mut next = self.clone();
        let mut returned = Vec::new();
        if let Some(stack) = next.cursor.take() {
            returned.push(stack);
        }
        for slot in &mut next.crafting {
            if let Some(stack) = slot.take() {
                returned.push(stack);
            }
        }
        next.craft_result = None;
        next.craft_remainder_source = None;
        next.ghost_recipe = None;
        next.pointer = None;
        if returned.iter().any(|item| !basic_pickup_supported(item)) {
            return None;
        }
        let mut drops = Vec::new();
        for stack in returned {
            if let Some(remainder) = next.insert_returned(stack) {
                drops.push(remainder);
            }
        }
        next.menu = None;
        next.revision = self.revision.wrapping_add(1);
        *self = next;
        Some(drops)
    }

    /// Apply inventory death drops, then close the active container. Evaluate
    /// enchantments and the container return on a clone first, so unsupported
    /// components cannot leave half of an inventory modified.
    pub(crate) fn take_death_drops(&mut self, keep_inventory: bool) -> anyhow::Result<DeathDrops> {
        use anyhow::{Context, ensure};
        let mut next = self.clone();
        let mut vanishing = Vec::new();
        if !keep_inventory {
            for item in self
                .storage
                .iter()
                .chain(std::iter::once(&self.offhand))
                .chain(self.armor.iter().rev())
            {
                let mut prevents_drop = false;
                if let Some(enchantments) = item
                    .as_ref()
                    .and_then(|stack| stack.components.get("minecraft:enchantments"))
                {
                    let Tag::Compound(entries) = enchantments else {
                        anyhow::bail!("item enchantments are not a compound");
                    };
                    for (name, level) in entries {
                        let name = String::from_utf16(&name.0).context("invalid enchantment id")?;
                        let id = ResourceId::parse(&name)?;
                        ensure!(
                            level
                                .as_java_int()
                                .is_some_and(|value| (1..=255).contains(&value)),
                            "invalid enchantment level"
                        );
                        let registry = self
                            .enchantments
                            .as_ref()
                            .context("active enchantment registry is unavailable")?;
                        prevents_drop |= registry.prevents_equipment_drop(&id)?;
                    }
                }
                vanishing.push(prevents_drop);
            }
        }
        let mut drops = Vec::new();
        if !keep_inventory {
            // EntityEquipment.dropAll iterates OFFHAND, FEET, LEGS, CHEST,
            // HEAD after the 36 ordinary slots. Armor is stored head first here.
            for (slot, vanish) in next
                .storage
                .iter_mut()
                .chain(std::iter::once(&mut next.offhand))
                .chain(next.armor.iter_mut().rev())
                .zip(vanishing)
            {
                if let Some(stack) = slot.take()
                    && !vanish
                {
                    drops.push(stack);
                }
            }
        }
        let container_overflow = if next.is_open() {
            next.toggle_with_drops()
                .context("cannot safely return the open container's items")?
        } else {
            ensure!(
                next.cursor.is_none() && next.crafting.iter().all(Option::is_none),
                "closed container has unhandled items"
            );
            Vec::new()
        };
        let retained_without_keep = !keep_inventory
            && (next.storage.iter().any(Option::is_some)
                || next.armor.iter().any(Option::is_some)
                || next.offhand.is_some());
        next.revision = self.revision.wrapping_add(1);
        *self = next;
        Ok(DeathDrops {
            inventory: drops,
            container_overflow,
            retained_without_keep,
        })
    }

    fn insert_returned(&mut self, mut item: ItemStack) -> Option<ItemStack> {
        let Some(max) = item.max_count else {
            return Some(item);
        };
        loop {
            let has_room = |existing: &ItemStack| {
                existing.same_item_and_components(&item) && existing.count < max
            };
            let selected = self.selected as usize;
            let target = if self.storage[selected].as_ref().is_some_and(has_room) {
                Some(&mut self.storage[selected])
            } else if self.offhand.as_ref().is_some_and(has_room) {
                Some(&mut self.offhand)
            } else if let Some(index) = self
                .storage
                .iter()
                .position(|stack| stack.as_ref().is_some_and(has_room))
            {
                Some(&mut self.storage[index])
            } else if let Some(index) = self.storage.iter().position(Option::is_none) {
                Some(&mut self.storage[index])
            } else {
                None
            };
            let Some(target) = target else {
                return Some(item);
            };
            let amount = match target {
                Some(existing) => {
                    let amount = item.count.min(max - existing.count);
                    existing.count += amount;
                    amount
                }
                None => {
                    let amount = item.count.min(max);
                    let mut placed = item.clone();
                    placed.count = amount;
                    *target = Some(placed);
                    amount
                }
            };
            item.count -= amount;
            if item.count == 0 {
                return None;
            }
        }
    }

    /// Split the selected hotbar stack for Q or Ctrl+Q while playing.
    pub fn drop_selected(&mut self, all: bool) -> Option<ItemStack> {
        if self.is_open() {
            return None;
        }
        let item = split_supported(&mut self.storage[self.selected as usize], all)?;
        self.revision = self.revision.wrapping_add(1);
        Some(item)
    }

    /// Q over a normal inventory slot works only when no stack is carried.
    pub fn throw_slot(&mut self, slot: PlayerSlot, all: bool) -> Option<ItemStack> {
        self.throw_slot_with_mode(slot, all, false)
    }

    pub fn throw_slot_with_mode(
        &mut self,
        slot: PlayerSlot,
        all: bool,
        creative: bool,
    ) -> Option<ItemStack> {
        if !self.is_open() || self.cursor.is_some() {
            return None;
        }
        if !matches!(self.menu, Some(InventoryMenu::Player))
            && matches!(slot, PlayerSlot::Offhand | PlayerSlot::Armor(_))
        {
            return None;
        }
        if let PlayerSlot::Armor(index) = slot
            && (!matches!(self.menu, Some(InventoryMenu::Player))
                || !self.can_take_equipment(self.armor.get(index as usize)?.as_ref(), creative))
        {
            return None;
        }
        let crafting_len = self.crafting_len();
        let target = match slot {
            PlayerSlot::Storage(index) => self.storage.get_mut(index as usize),
            PlayerSlot::Crafting(index) if (index as usize) < crafting_len => {
                self.crafting.get_mut(index as usize)
            }
            PlayerSlot::Crafting(_) => None,
            PlayerSlot::Offhand => Some(&mut self.offhand),
            PlayerSlot::Armor(index) => self.armor.get_mut(index as usize),
            PlayerSlot::CraftResult => None,
            PlayerSlot::Chest(index) if matches!(self.menu, Some(InventoryMenu::Chest { .. })) => {
                self.chest.as_mut()?.slots.get_mut(index as usize)
            }
            PlayerSlot::Chest(_) => None,
        }?;
        let item = split_supported(target, all)?;
        self.revision = self.revision.wrapping_add(1);
        Some(item)
    }

    /// Clicking outside the inventory drops all carried items on left click,
    /// or one item on right click.
    pub fn drop_cursor(&mut self, button: ClickButton) -> Option<ItemStack> {
        if !self.is_open() {
            return None;
        }
        let item = split_supported(&mut self.cursor, button == ClickButton::Primary)?;
        self.revision = self.revision.wrapping_add(1);
        Some(item)
    }

    pub fn set_slot(&mut self, slot: PlayerSlot, value: Option<ItemStack>) -> bool {
        let crafting_len = self.crafting_len();
        let target = match slot {
            PlayerSlot::Storage(index) => self.storage.get_mut(index as usize),
            PlayerSlot::Crafting(index) if (index as usize) < crafting_len => {
                self.crafting.get_mut(index as usize)
            }
            PlayerSlot::Crafting(_) => None,
            PlayerSlot::CraftResult => None,
            PlayerSlot::Armor(index) => self.armor.get_mut(index as usize),
            PlayerSlot::Offhand => Some(&mut self.offhand),
            PlayerSlot::Chest(index) if matches!(self.menu, Some(InventoryMenu::Chest { .. })) => {
                self.chest
                    .as_mut()
                    .and_then(|chest| chest.slots.get_mut(index as usize))
            }
            PlayerSlot::Chest(_) => None,
        };
        let Some(target) = target else {
            return false;
        };
        if *target == value {
            return false;
        }
        *target = value;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Handle ordinary slots and known equipment-slot rules.
    pub fn click(&mut self, slot: PlayerSlot, button: ClickButton) -> bool {
        self.click_with_mode(slot, button, false)
    }

    pub fn click_with_mode(
        &mut self,
        slot: PlayerSlot,
        button: ClickButton,
        creative: bool,
    ) -> bool {
        if !self.is_open() {
            return false;
        }
        let rules = match slot {
            PlayerSlot::Armor(index) => {
                if !matches!(self.menu, Some(InventoryMenu::Player)) || armor_slot(index).is_none()
                {
                    return false;
                }
                SlotRules {
                    max_count: 1,
                    may_take: self
                        .can_take_equipment(self.armor[index as usize].as_ref(), creative),
                    accepts_carried: self
                        .cursor
                        .as_ref()
                        .is_some_and(|item| self.armor_can_accept(index, item)),
                    accepts_existing: true,
                }
            }
            PlayerSlot::Offhand if !matches!(self.menu, Some(InventoryMenu::Player)) => {
                return false;
            }
            _ => SlotRules::STANDARD,
        };
        let crafting_len = self.crafting_len();
        let target = match slot {
            PlayerSlot::Storage(index) => self.storage.get_mut(index as usize),
            PlayerSlot::Crafting(index) if (index as usize) < crafting_len => {
                self.crafting.get_mut(index as usize)
            }
            PlayerSlot::Crafting(_) => None,
            PlayerSlot::CraftResult => None,
            PlayerSlot::Offhand => Some(&mut self.offhand),
            PlayerSlot::Armor(index) => self.armor.get_mut(index as usize),
            PlayerSlot::Chest(index) if matches!(self.menu, Some(InventoryMenu::Chest { .. })) => {
                self.chest
                    .as_mut()
                    .and_then(|chest| chest.slots.get_mut(index as usize))
            }
            PlayerSlot::Chest(_) => None,
        };
        let Some(target) = target else {
            return false;
        };
        if target
            .as_ref()
            .is_some_and(|item| !basic_pickup_supported(item))
            || self
                .cursor
                .as_ref()
                .is_some_and(|item| !basic_pickup_supported(item))
        {
            return false;
        }
        if pickup(target, &mut self.cursor, button, rules) {
            self.revision = self.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Shift-click a supported ordinary stack between the player inventory
    /// sections using InventoryMenu's merge-first ordering.
    pub fn quick_move(&mut self, slot: PlayerSlot) -> bool {
        self.quick_move_with_mode(slot, false)
    }

    pub fn quick_move_with_mode(&mut self, slot: PlayerSlot, creative: bool) -> bool {
        if !self.is_open() {
            return false;
        }
        if matches!(self.menu, Some(InventoryMenu::Chest { .. })) {
            return self.quick_move_chest(slot);
        }
        let table = matches!(self.menu, Some(InventoryMenu::CraftingTable { .. }));
        if table && matches!(slot, PlayerSlot::Offhand | PlayerSlot::Armor(_)) {
            return false;
        }
        if let PlayerSlot::Armor(index) = slot {
            let Some(equipped) = self.armor.get(index as usize) else {
                return false;
            };
            if !self.can_take_equipment(equipped.as_ref(), creative) {
                return false;
            }
        }
        let crafting_len = self.crafting_len();
        let source = match slot {
            PlayerSlot::Storage(index) => self.storage.get_mut(index as usize),
            PlayerSlot::Crafting(index) if (index as usize) < crafting_len => {
                self.crafting.get_mut(index as usize)
            }
            PlayerSlot::Crafting(_) => None,
            PlayerSlot::CraftResult => None,
            PlayerSlot::Offhand => Some(&mut self.offhand),
            PlayerSlot::Armor(index) => self.armor.get_mut(index as usize),
            PlayerSlot::Chest(_) => None,
        };
        let Some(source) = source else {
            return false;
        };
        let Some(mut item) = source.take() else {
            return false;
        };
        if !basic_pickup_supported(&item) || item.max_count.is_none() {
            *source = Some(item);
            return false;
        }
        let before = item.count;
        if !table && matches!(slot, PlayerSlot::Storage(_)) {
            let destination = match crate::equippable::preferred_slot(&item) {
                Some(EquipmentSlot::Head) => Some(PlayerSlot::Armor(0)),
                Some(EquipmentSlot::Chest) => Some(PlayerSlot::Armor(1)),
                Some(EquipmentSlot::Legs) => Some(PlayerSlot::Armor(2)),
                Some(EquipmentSlot::Feet) => Some(PlayerSlot::Armor(3)),
                Some(EquipmentSlot::Offhand) => Some(PlayerSlot::Offhand),
                _ => None,
            };
            if let Some(destination) = destination
                && self.slot(destination).is_none()
            {
                if matches!(destination, PlayerSlot::Armor(index) if !self.armor_can_accept(index, &item))
                {
                    *self.mutable_slot(slot).expect("checked source") = Some(item);
                    return false;
                }
                let limit = if matches!(destination, PlayerSlot::Armor(_)) {
                    1
                } else {
                    item.max_count.expect("resolved stack")
                };
                let amount = item.count.min(limit);
                let mut placed = item.clone();
                placed.count = amount;
                item.count -= amount;
                let remainder = item.count > 0;
                *self
                    .mutable_slot(destination)
                    .expect("checked equipment destination") = Some(placed);
                *self.mutable_slot(slot).expect("checked source") =
                    (item.count > 0).then_some(item);
                self.revision = self.revision.wrapping_add(1);
                // QUICK_MOVE repeats while an original stack remains in place.
                if remainder {
                    self.quick_move_with_mode(slot, creative);
                }
                return true;
            }
        }
        let indexes: Vec<usize> = match slot {
            PlayerSlot::Storage(index) if index < 9 => (9..36).collect(),
            PlayerSlot::Storage(_) => (0..9).collect(),
            PlayerSlot::Crafting(_) | PlayerSlot::Offhand | PlayerSlot::Armor(_) => {
                (9..36).chain(0..9).collect()
            }
            PlayerSlot::CraftResult => unreachable!(),
            PlayerSlot::Chest(_) => unreachable!(),
        };
        let craft_indexes: Vec<usize> = (0..crafting_len).collect();
        loop {
            let to_crafting = table && matches!(slot, PlayerSlot::Storage(_));
            let moved = (to_crafting
                && move_stack_to(&mut self.crafting, &craft_indexes, &mut item))
                || move_stack_to(&mut self.storage, &indexes, &mut item);
            if !moved || item.count == 0 || !table {
                break;
            }
        }
        let source = match slot {
            PlayerSlot::Storage(index) => &mut self.storage[index as usize],
            PlayerSlot::Crafting(index) => &mut self.crafting[index as usize],
            PlayerSlot::Offhand => &mut self.offhand,
            PlayerSlot::Armor(index) => &mut self.armor[index as usize],
            PlayerSlot::CraftResult => unreachable!(),
            PlayerSlot::Chest(_) => unreachable!(),
        };
        let changed = item.count != before;
        *source = (item.count != 0).then_some(item);
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    fn quick_move_chest(&mut self, slot: PlayerSlot) -> bool {
        let Some(chest) = self.chest.as_mut() else {
            return false;
        };
        let chest_len = chest.slots.len();
        let (source, destination, indexes): (
            &mut Option<ItemStack>,
            &mut [Option<ItemStack>],
            Vec<usize>,
        ) = match slot {
            PlayerSlot::Chest(index) if usize::from(index) < chest_len => (
                &mut chest.slots[index as usize],
                &mut self.storage,
                (0..9).rev().chain((9..36).rev()).collect(),
            ),
            PlayerSlot::Storage(index) if index < 36 => (
                &mut self.storage[index as usize],
                &mut chest.slots,
                (0..chest_len).collect(),
            ),
            _ => return false,
        };
        let Some(mut item) = source.take() else {
            return false;
        };
        if !basic_pickup_supported(&item) {
            *source = Some(item);
            return false;
        }
        let changed = move_stack_to(destination, &indexes, &mut item);
        *source = (item.count != 0).then_some(item);
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    fn crafting_preview(&self, recipes: &CraftingRecipes) -> Option<(ItemStack, Option<usize>)> {
        let width = self.crafting_width();
        let grid = &self.crafting[..width * width];
        if !grid
            .iter()
            .flatten()
            .all(|item| basic_pickup_supported(item) && ordinary_return_supported(item))
        {
            return None;
        }
        let slots: Vec<Option<&str>> = grid
            .iter()
            .map(|slot| slot.as_ref().map(ItemStack::id))
            .collect();
        let count = slots.iter().flatten().count();
        for candidate in recipes.candidates(count) {
            match candidate {
                CraftingCandidate::Ordinary(recipe)
                    if recipe.matches(width, width, &slots, &recipes.tags) =>
                {
                    let id = format!("{}:{}", recipe.result.id.namespace, recipe.result.id.path);
                    let max = ordinary_item_default_max(&id)?;
                    let empty_components =
                        recipe.result.components.as_ref().is_none_or(|value| {
                            value.as_object().is_some_and(|map| map.is_empty())
                        });
                    if !empty_components || recipe.result.count > max {
                        return None;
                    }
                    return ItemStack::new(id, recipe.result.count, max, Tag::Compound(vec![]))
                        .map(|item| (item, None));
                }
                CraftingCandidate::BannerDuplicate(recipe) => {
                    let Some(source) = banner_duplicate_source(grid, recipe, recipes) else {
                        continue;
                    };
                    let components = banner_result_components(
                        &grid[source].as_ref()?.components,
                        recipe.result.components.as_ref(),
                    )?;
                    let id = format!("{}:{}", recipe.result.id.namespace, recipe.result.id.path);
                    let max = crate::equippable::saved_inventory_max(&id, &components)?;
                    if recipe.result.count > max {
                        return None;
                    }
                    let output = ItemStack::new(id, recipe.result.count, max, components)?;
                    return (basic_pickup_supported(&output) && ordinary_return_supported(&output))
                        .then_some((output, Some(source)));
                }
                CraftingCandidate::ShieldDecoration(recipe) => {
                    let Some((banner, target)) = shield_decoration_sources(grid, recipe, recipes)
                    else {
                        continue;
                    };
                    let banner = grid[banner].as_ref()?;
                    let target = grid[target].as_ref()?;
                    let mut components = banner_result_components(
                        &target.components,
                        recipe.result.components.as_ref(),
                    )?;
                    let Tag::Compound(fields) = &mut components else {
                        return None;
                    };
                    fields.retain(|(key, _)| {
                        !key.matches("minecraft:base_color")
                            && !key.matches("!minecraft:base_color")
                            && !key.matches("minecraft:banner_patterns")
                            && !key.matches("!minecraft:banner_patterns")
                    });
                    if let Some(patterns) = banner.components.get("minecraft:banner_patterns") {
                        fields.push(("minecraft:banner_patterns".into(), patterns.clone()));
                    }
                    fields.push((
                        "minecraft:base_color".into(),
                        Tag::String(banner_color(banner.id())?.into()),
                    ));
                    let id = format!("{}:{}", recipe.result.id.namespace, recipe.result.id.path);
                    let max = saved_item_max(&id, &components)?;
                    if recipe.result.count > max {
                        return None;
                    }
                    let output = ItemStack::new(id, recipe.result.count, max, components)?;
                    return (basic_pickup_supported(&output) && ordinary_return_supported(&output))
                        .then_some((output, None));
                }
                _ => {}
            }
        }
        None
    }

    /// Refresh a result only where input and output item behavior is known.
    pub fn refresh_crafting(&mut self, recipes: &CraftingRecipes) {
        if matches!(self.menu, Some(InventoryMenu::Chest { .. })) {
            return;
        }
        let (result, remainder_source) = match self.crafting_preview(recipes) {
            Some((result, source)) => (Some(result), source),
            None => (None, None),
        };
        if self.craft_result != result || self.craft_remainder_source != remainder_source {
            self.craft_result = result;
            self.craft_remainder_source = remainder_source;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Apply a known recipe-book entry to the current crafting grid. The
    /// transaction is refused if the existing grid cannot be returned safely.
    pub fn place_book_recipe(
        &mut self,
        recipe: &CraftingRecipe,
        recipes: &CraftingRecipes,
        use_max: bool,
    ) -> RecipeBookPlacement {
        if !self.is_open()
            || matches!(self.menu, Some(InventoryMenu::Chest { .. }))
            || !self.recipe_book.known.contains(&recipe.id)
        {
            return RecipeBookPlacement::Unchanged;
        }
        let width = self.crafting_width();
        if recipe.book_layout(width, width).is_none() {
            return RecipeBookPlacement::Unchanged;
        }
        let stacks = self.recipe_book_available();
        let available = RecipeBookInventory::new(&stacks);
        let assignment = |amount| {
            recipe.book_ingredients_counted(width, width, &recipes.tags, &available, amount)
        };
        let mut lo = 0;
        let mut hi = 100;
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if assignment(mid).is_some() {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let grid: Vec<_> = self.crafting[..width * width]
            .iter()
            .map(|slot| slot.as_ref().map(ItemStack::id))
            .collect();
        let matches = recipe.matches(width, width, &grid, &recipes.tags);
        if lo > 0
            && matches
            && self.crafting[..width * width]
                .iter()
                .flatten()
                .any(|item| item.count.saturating_add(1) > lo.min(item.max_count.unwrap_or(0)))
        {
            return RecipeBookPlacement::Unchanged;
        }
        let amount = if use_max {
            lo
        } else if matches {
            self.crafting[..width * width]
                .iter()
                .flatten()
                .map(ItemStack::count)
                .min()
                .unwrap_or(0)
                .saturating_add(1)
        } else {
            1
        };
        let mut selected = (lo > 0).then(|| assignment(amount)).flatten();
        let mut selected_amount = amount;
        if let Some(items) = &selected {
            for id in items.iter().flatten() {
                selected_amount = selected_amount.min(ordinary_item_default_max(id).unwrap_or(0));
            }
            if selected_amount != amount {
                selected = (selected_amount > 0)
                    .then(|| assignment(selected_amount))
                    .flatten();
            }
        }
        drop(available);
        drop(stacks);
        let mut next = self.clone();
        for index in 0..width * width {
            if let Some(stack) = next.crafting[index].take()
                && (!ordinary_return_supported(&stack) || next.insert_returned(stack).is_some())
            {
                return RecipeBookPlacement::Unchanged;
            }
        }
        next.craft_result = None;
        next.craft_remainder_source = None;
        let Some(selected) = selected else {
            next.ghost_recipe = Some(recipe.id.clone());
            next.revision = self.revision.wrapping_add(1);
            *self = next;
            return RecipeBookPlacement::Ghost;
        };
        for (index, id) in selected.into_iter().enumerate() {
            let Some(id) = id else {
                continue;
            };
            let mut remaining = selected_amount;
            while remaining > 0 {
                let source = next.storage.iter().position(|slot| {
                    slot.as_ref().is_some_and(|item| {
                        item.id() == id
                            && recipe_book_usable(item)
                            && next.crafting[index]
                                .as_ref()
                                .is_none_or(|placed| placed.same_item_and_components(item))
                    })
                });
                let Some(source) = source else {
                    break;
                };
                let item = next.storage[source].as_mut().expect("located item");
                let take = remaining.min(item.count);
                let mut part = item.clone();
                part.count = take;
                item.count -= take;
                if item.count == 0 {
                    next.storage[source] = None;
                }
                if let Some(placed) = &mut next.crafting[index] {
                    placed.count += take;
                } else {
                    next.crafting[index] = Some(part);
                }
                remaining -= take;
            }
        }
        next.ghost_recipe = None;
        next.revision = self.revision.wrapping_add(1);
        next.refresh_crafting(recipes);
        *self = next;
        RecipeBookPlacement::Placed
    }

    /// A vanilla result slot yields the whole output even for a secondary click.
    pub fn take_crafting_result(&mut self, recipes: &CraftingRecipes) -> Option<Vec<ItemStack>> {
        self.take_crafting_result_with_mode(recipes, false)
    }

    pub(crate) fn take_crafting_result_with_mode(
        &mut self,
        recipes: &CraftingRecipes,
        creative: bool,
    ) -> Option<Vec<ItemStack>> {
        if !self.is_open() || matches!(self.menu, Some(InventoryMenu::Chest { .. })) {
            return None;
        }
        self.refresh_crafting(recipes);
        let output = self.craft_result.clone()?;
        match &mut self.cursor {
            None => self.cursor = Some(output),
            Some(cursor)
                if cursor.same_item_and_components(&output)
                    && cursor.count.saturating_add(output.count)
                        <= cursor.max_count.expect("resolved output") =>
            {
                cursor.count += output.count;
            }
            Some(_) => return None,
        }
        Some(self.consume_crafting_ingredients(recipes, creative))
    }

    fn consume_crafting_ingredients(
        &mut self,
        recipes: &CraftingRecipes,
        creative: bool,
    ) -> Vec<ItemStack> {
        let mut drops = Vec::new();
        let patterned_banner = self.craft_remainder_source;
        for index in 0..self.crafting_width() * self.crafting_width() {
            let Some(item) = self.crafting[index].as_mut() else {
                continue;
            };
            let remainder = if patterned_banner == Some(index) {
                item.with_count(1)
            } else {
                crafting_remainder(item.id())
            };
            item.count -= 1;
            if item.count == 0 {
                self.crafting[index] = remainder;
            } else if let Some(remainder) = remainder {
                if item.same_item_and_components(&remainder) {
                    item.count += remainder.count;
                } else if let Some(remainder) = self.insert_returned(remainder) {
                    if !creative {
                        drops.push(remainder);
                    }
                }
            }
        }
        self.revision = self.revision.wrapping_add(1);
        self.refresh_crafting(recipes);
        drops
    }

    /// Shift-click the result of an open crafting menu, including partial
    /// output that vanilla drops when the inventory cannot accept it all.
    pub fn quick_crafting_result(&mut self, recipes: &CraftingRecipes) -> Option<Vec<ItemStack>> {
        self.quick_crafting_result_with_mode(recipes, false)
    }

    pub(crate) fn quick_crafting_result_with_mode(
        &mut self,
        recipes: &CraftingRecipes,
        creative: bool,
    ) -> Option<Vec<ItemStack>> {
        if !self.is_open() || matches!(self.menu, Some(InventoryMenu::Chest { .. })) {
            return None;
        }
        self.refresh_crafting(recipes);
        let initial = self.craft_result.as_ref()?.id.clone();
        let indexes: Vec<usize> = (0..9).rev().chain((9..36).rev()).collect();
        let mut drops = Vec::new();
        let mut moved_any = false;
        // A legal stack has at most 99 items; cap malformed oversized input so
        // one click cannot monopolize the fixed-tick loop.
        for _ in 0..99 {
            let Some(mut output) = self.craft_result.clone().filter(|item| item.id == initial)
            else {
                break;
            };
            if !move_stack_to(&mut self.storage, &indexes, &mut output) {
                break;
            }
            moved_any = true;
            if output.count > 0 {
                drops.push(output);
            }
            drops.extend(self.consume_crafting_ingredients(recipes, creative));
        }
        moved_any.then_some(drops)
    }
}

fn banner_duplicate_source(
    grid: &[Option<ItemStack>],
    recipe: &BannerDuplicateRecipe,
    recipes: &CraftingRecipes,
) -> Option<usize> {
    if grid.iter().flatten().count() != 2 {
        return None;
    }
    let mut color = None;
    let mut patterned = None;
    let mut blank = false;
    for (index, item) in grid
        .iter()
        .enumerate()
        .filter_map(|(index, item)| item.as_ref().map(|item| (index, item)))
    {
        if !is_banner_item(item.id())
            || recipe.banner.matches_resolved(item.id(), &recipes.tags) != Some(true)
        {
            return None;
        }
        if color.is_some_and(|id| id != item.id()) {
            return None;
        }
        color = Some(item.id());
        let layers = match item.components.get("minecraft:banner_patterns") {
            None => 0,
            Some(value @ Tag::List { values, .. }) if valid_banner_patterns(value) => values.len(),
            Some(_) => return None,
        };
        match layers {
            0 if !blank => blank = true,
            1..=6 if patterned.is_none() => patterned = Some(index),
            _ => return None,
        }
    }
    blank.then_some(patterned).flatten()
}

fn shield_decoration_sources(
    grid: &[Option<ItemStack>],
    recipe: &ShieldDecorationRecipe,
    recipes: &CraftingRecipes,
) -> Option<(usize, usize)> {
    if grid.iter().flatten().count() != 2 {
        return None;
    }
    let mut banner = None;
    let mut target = None;
    for (index, item) in grid
        .iter()
        .enumerate()
        .filter_map(|(index, item)| item.as_ref().map(|item| (index, item)))
    {
        if recipe.banner.matches_resolved(item.id(), &recipes.tags) == Some(true)
            && is_banner_item(item.id())
        {
            if banner.replace(index).is_some() {
                return None;
            }
        } else if recipe.target.matches_resolved(item.id(), &recipes.tags) == Some(true) {
            if target.replace(index).is_some() {
                return None;
            }
            if let Some(patterns) = item.components.get("minecraft:banner_patterns") {
                if !valid_banner_patterns(patterns)
                    || !matches!(patterns, Tag::List { values, .. } if values.is_empty())
                {
                    return None;
                }
            }
        } else {
            return None;
        }
    }
    Some((banner?, target?))
}

/// Apply the component-patch forms currently understood for special recipes.
/// Unknown component codecs are not guessed.
fn banner_result_components(source: &Tag, patch: Option<&serde_json::Value>) -> Option<Tag> {
    use native_persistence::nbt::TagType;
    let Tag::Compound(mut fields) = source.clone() else {
        return None;
    };
    let Some(patch) = patch else {
        return Some(Tag::Compound(fields));
    };
    let mut seen = BTreeSet::new();
    for (raw, value) in patch.as_object()? {
        let (removed, raw_id) = raw
            .strip_prefix('!')
            .map_or((false, raw.as_str()), |id| (true, id));
        let id = ResourceId::parse(raw_id).ok()?;
        let id = format!("{}:{}", id.namespace, id.path);
        if !seen.insert(id.clone()) {
            return None;
        }
        let replacement = match (removed, id.as_str()) {
            (false, "minecraft:custom_name") => Tag::String(value.as_str()?.into()),
            (false, "minecraft:base_color") => {
                let color = Tag::String(value.as_str()?.into());
                if !valid_base_color(&color) {
                    return None;
                }
                color
            }
            (false, "minecraft:max_stack_size") => {
                let max = value.as_u64()?;
                if !(1..=99).contains(&max) {
                    return None;
                }
                Tag::Int(max as i32)
            }
            (false, "minecraft:banner_patterns") => {
                let values = value
                    .as_array()?
                    .iter()
                    .map(|layer| {
                        let layer = layer.as_object()?;
                        if layer.len() != 2 {
                            return None;
                        }
                        Some(Tag::Compound(vec![
                            (
                                "pattern".into(),
                                Tag::String(layer.get("pattern")?.as_str()?.into()),
                            ),
                            (
                                "color".into(),
                                Tag::String(layer.get("color")?.as_str()?.into()),
                            ),
                        ]))
                    })
                    .collect::<Option<Vec<_>>>()?;
                let tag = Tag::List {
                    element_type: if values.is_empty() {
                        TagType::End
                    } else {
                        TagType::Compound
                    },
                    values,
                };
                if !valid_banner_patterns(&tag) {
                    return None;
                }
                tag
            }
            (
                true,
                "minecraft:banner_patterns" | "minecraft:custom_name" | "minecraft:base_color",
            ) if value.as_object().is_some_and(|map| map.is_empty()) => Tag::Compound(vec![]),
            _ => return None,
        };
        let removed_id = format!("!{id}");
        fields.retain(|(key, _)| !key.matches(&id) && !key.matches(&removed_id));
        if !removed {
            fields.push((id.as_str().into(), replacement));
        } else if matches!(
            id.as_str(),
            "minecraft:banner_patterns" | "minecraft:base_color"
        ) {
            fields.push((removed_id.as_str().into(), replacement));
        }
    }
    Some(Tag::Compound(fields))
}

fn crafting_remainder(id: &str) -> Option<ItemStack> {
    let (id, max) = match id {
        "minecraft:water_bucket" | "minecraft:lava_bucket" | "minecraft:milk_bucket" => {
            ("minecraft:bucket", 16)
        }
        "minecraft:honey_bottle" | "minecraft:dragon_breath" => ("minecraft:glass_bottle", 64),
        _ => return None,
    };
    ItemStack::new(id.into(), 1, max, Tag::Compound(vec![]))
}

fn move_stack_to(slots: &mut [Option<ItemStack>], indexes: &[usize], item: &mut ItemStack) -> bool {
    let Some(max) = item.max_count else {
        return false;
    };
    let before = item.count;
    for &index in indexes {
        if let Some(existing) = &mut slots[index]
            && existing.same_item_and_components(item)
        {
            let amount = item.count.min(max.saturating_sub(existing.count));
            existing.count += amount;
            item.count -= amount;
            if item.count == 0 {
                break;
            }
        }
    }
    if item.count != 0
        && let Some(index) = indexes
            .iter()
            .copied()
            .find(|&index| slots[index].is_none())
    {
        let amount = item.count.min(max);
        let mut moved = item.clone();
        moved.count = amount;
        slots[index] = Some(moved);
        item.count -= amount;
    }
    item.count != before
}

fn basic_pickup_supported(item: &ItemStack) -> bool {
    item.max_count.is_some()
        && crate::equippable::saved_inventory_max(item.id(), &item.components) == item.max_count
        && max_component_consistent(item)
}

fn recipe_book_usable(item: &ItemStack) -> bool {
    ordinary_return_supported(item)
        && item
            .components
            .get("minecraft:damage")
            .and_then(Tag::as_java_int)
            .is_none_or(|damage| damage == 0)
}

pub(crate) fn ordinary_return_supported(item: &ItemStack) -> bool {
    item.max_count.is_some()
        && saved_item_max(item.id(), &item.components) == item.max_count
        && max_component_consistent(item)
}

fn split_supported(source: &mut Option<ItemStack>, all: bool) -> Option<ItemStack> {
    let stack = source.as_mut()?;
    if stack.max_count.is_none() || !basic_pickup_supported(stack) {
        return None;
    }
    let count = if all { stack.count } else { 1 };
    let mut dropped = stack.clone();
    dropped.count = count;
    stack.count -= count;
    if stack.count == 0 {
        *source = None;
    }
    Some(dropped)
}

pub fn basic_item_max(id: &str) -> Option<u32> {
    match id {
        "minecraft:grass_block"
        | "minecraft:dirt"
        | "minecraft:coarse_dirt"
        | "minecraft:rooted_dirt"
        | "minecraft:podzol"
        | "minecraft:mycelium"
        | "minecraft:dirt_path"
        | "minecraft:farmland"
        | "minecraft:stone"
        | "minecraft:stone_bricks"
        | "minecraft:stone_button"
        | "minecraft:lever"
        | "minecraft:redstone_block"
        | "minecraft:lodestone"
        | "minecraft:redstone_lamp"
        | "minecraft:diamond_block"
        | "minecraft:honey_block"
        | "minecraft:emerald_block"
        | "minecraft:iron_block"
        | "minecraft:moss_block"
        | "minecraft:tuff"
        | "minecraft:coal_ore"
        | "minecraft:deepslate_coal_ore"
        | "minecraft:iron_ore"
        | "minecraft:deepslate_iron_ore"
        | "minecraft:copper_ore"
        | "minecraft:deepslate_copper_ore"
        | "minecraft:gold_ore"
        | "minecraft:deepslate_gold_ore"
        | "minecraft:diamond_ore"
        | "minecraft:deepslate_diamond_ore"
        | "minecraft:emerald_ore"
        | "minecraft:deepslate_emerald_ore"
        | "minecraft:lapis_ore"
        | "minecraft:deepslate_lapis_ore"
        | "minecraft:redstone_ore"
        | "minecraft:deepslate_redstone_ore"
        | "minecraft:nether_gold_ore"
        | "minecraft:nether_quartz_ore"
        | "minecraft:snow"
        | "minecraft:snow_block" => Some(64),
        _ => None,
    }
}

// These families are implemented as game behavior, not as a generated copy of
// the installed registry. Unknown items remain unresolved until their item
// semantics (including stack limits and special click handlers) are available.
const TOOL_MATERIALS: &[&str] = &[
    "wooden",
    "stone",
    "copper",
    "iron",
    "golden",
    "diamond",
    "netherite",
];
const TOOL_KINDS: &[&str] = &["sword", "shovel", "pickaxe", "axe", "hoe"];
const WOODS: &[&str] = &[
    "oak", "spruce", "birch", "jungle", "acacia", "dark_oak", "mangrove", "cherry", "pale_oak",
    "poplar",
];
const STACKABLE_ITEMS: &[&str] = &[
    "cobblestone",
    "tnt",
    "heart_of_the_sea",
    "prismarine_crystals",
    "sand",
    "red_sand",
    "gravel",
    "glass",
    "crafting_table",
    "furnace",
    "chest",
    "trapped_chest",
    "torch",
    "hanging_roots",
    "bamboo_planks",
    "bamboo_mosaic",
    "bamboo_block",
    "stripped_bamboo_block",
    "crimson_planks",
    "warped_planks",
    "crimson_stem",
    "warped_stem",
    "stripped_crimson_stem",
    "stripped_warped_stem",
    "crimson_hyphae",
    "warped_hyphae",
    "stripped_crimson_hyphae",
    "stripped_warped_hyphae",
    "stick",
    "bowl",
    "glass_bottle",
    "dragon_breath",
    "brick",
    "clay_ball",
    "slime_ball",
    "flint",
    "string",
    "feather",
    "leather",
    "bone",
    "bone_meal",
    "coal",
    "charcoal",
    "diamond",
    "amethyst_shard",
    "arrow",
    "tipped_arrow",
    "emerald",
    "lapis_lazuli",
    "redstone",
    "compass",
    "recovery_compass",
    "clock",
    "quartz",
    "raw_iron",
    "raw_gold",
    "raw_copper",
    "iron_ingot",
    "gold_ingot",
    "gold_nugget",
    "copper_ingot",
    "netherite_ingot",
    "netherite_scrap",
    "wheat",
    "wheat_seeds",
    "pumpkin_seeds",
    "melon_seeds",
    "beetroot_seeds",
    "paper",
    "sugar",
    "gunpowder",
    "apple",
    "golden_apple",
    "enchanted_golden_apple",
    "bread",
    "carrot",
    "golden_carrot",
    "potato",
    "baked_potato",
    "poisonous_potato",
    "beetroot",
    "melon_slice",
    "dried_kelp",
    "sweet_berries",
    "glow_berries",
    "cod",
    "cooked_cod",
    "salmon",
    "cooked_salmon",
    "tropical_fish",
    "pufferfish",
    "beef",
    "cooked_beef",
    "porkchop",
    "cooked_porkchop",
    "mutton",
    "cooked_mutton",
    "chicken",
    "cooked_chicken",
    "rabbit",
    "cooked_rabbit",
    "rotten_flesh",
    "spider_eye",
    "pumpkin_pie",
    "cookie",
    "chorus_fruit",
];

pub(crate) fn is_vanilla_spear(id: &str) -> bool {
    matches!(
        id,
        "minecraft:wooden_spear"
            | "minecraft:stone_spear"
            | "minecraft:copper_spear"
            | "minecraft:iron_spear"
            | "minecraft:golden_spear"
            | "minecraft:diamond_spear"
            | "minecraft:netherite_spear"
    )
}

/// Default main-hand attack-speed modifier from the 26.3 item prototype.
/// A component patch can replace or remove this modifier for an individual stack.
pub fn vanilla_attack_speed_modifier(id: &str) -> Option<f64> {
    let name = id.strip_prefix("minecraft:")?;
    match name {
        "mace" => return Some(f64::from(-3.4_f32)),
        "trident" => return Some(f64::from(-2.9_f32)),
        _ => {}
    }
    let (material, kind) = name.split_once('_')?;
    let tier = match material {
        "wooden" | "golden" => 0,
        "stone" | "copper" => 1,
        "iron" => 2,
        "diamond" => 3,
        "netherite" => 4,
        _ => return None,
    };
    Some(match kind {
        "sword" => f64::from(-2.4_f32),
        "shovel" => -3.0,
        "pickaxe" => f64::from(-2.8_f32),
        "axe" => f64::from(match material {
            "wooden" | "stone" | "copper" => -3.2_f32,
            "iron" => -3.1_f32,
            _ => -3.0_f32,
        }),
        "hoe" => [-3.0, -2.0, -1.0, 0.0, 0.0][tier],
        "spear" => match material {
            "wooden" => -2.4615384340286255,
            "stone" => -2.666666626930237,
            "copper" => -2.8235294818878174,
            "iron" | "golden" => -2.9473683834075928,
            "diamond" => -3.0476189851760864,
            "netherite" => -3.13043475151062,
            _ => unreachable!(),
        },
        _ => return None,
    })
}

/// Java routes attack input by component presence, before targeting a block.
pub(crate) fn has_piercing_weapon(item: Option<&ItemStack>) -> bool {
    item.is_some_and(|item| {
        if item.components().get("minecraft:piercing_weapon").is_some() {
            true
        } else {
            is_vanilla_spear(item.id())
                && item
                    .components()
                    .get("!minecraft:piercing_weapon")
                    .is_none()
        }
    })
}

/// Vanilla defaults for ordinary items whose inventory behavior is implemented.
/// This does not mean their use, placement, tools, or rendering are complete.
pub fn ordinary_item_default_max(id: &str) -> Option<u32> {
    if is_banner_item(id) {
        return Some(16);
    }
    if matches!(
        id,
        "minecraft:shears"
            | "minecraft:shield"
            | "minecraft:cake"
            | "minecraft:milk_bucket"
            | "minecraft:potion"
            | "minecraft:leather_horse_armor"
            | "minecraft:golden_horse_armor"
            | "minecraft:copper_horse_armor"
            | "minecraft:iron_horse_armor"
            | "minecraft:diamond_horse_armor"
            | "minecraft:enchanted_book"
            | "minecraft:music_disc_otherside"
            | "minecraft:music_disc_13"
            | "minecraft:music_disc_cat"
            | "minecraft:wolf_armor"
            | "minecraft:wooden_spear"
            | "minecraft:stone_spear"
            | "minecraft:copper_spear"
            | "minecraft:iron_spear"
            | "minecraft:golden_spear"
            | "minecraft:diamond_spear"
            | "minecraft:netherite_spear"
            | "minecraft:copper_nautilus_armor"
            | "minecraft:iron_nautilus_armor"
            | "minecraft:golden_nautilus_armor"
            | "minecraft:diamond_nautilus_armor"
            | "minecraft:water_bucket"
            | "minecraft:lava_bucket"
            | "minecraft:mushroom_stew"
            | "minecraft:rabbit_stew"
            | "minecraft:beetroot_soup"
    ) {
        return Some(1);
    }
    if crate::stair_items::is_stair_item(id) {
        return Some(64);
    }
    if crate::slab_mining::material(id).is_some() {
        return Some(64);
    }
    if native_core::button::Button::from_id(id).is_some() && id.starts_with("minecraft:") {
        return Some(64);
    }
    if is_fence_or_door_item(id) {
        return Some(64);
    }
    if let Some(max) = basic_item_max(id) {
        return Some(max);
    }
    let name = id.strip_prefix("minecraft:")?;
    if matches!(name, "book" | "name_tag" | "ladder" | "glow_lichen") {
        return Some(64);
    }
    if matches!(name, "ender_pearl" | "snowball" | "honey_bottle" | "bucket") {
        return Some(16);
    }
    if STACKABLE_ITEMS.contains(&name) {
        return Some(64);
    }
    if TOOL_MATERIALS.iter().any(|material| {
        name.strip_prefix(material)
            .and_then(|suffix| suffix.strip_prefix('_'))
            .is_some_and(|suffix| TOOL_KINDS.contains(&suffix))
    }) {
        return Some(1);
    }
    let name = name.strip_prefix("stripped_").unwrap_or(name);
    for wood in WOODS {
        if let Some(suffix) = name.strip_prefix(wood).and_then(|s| s.strip_prefix('_'))
            && (matches!(suffix, "log" | "wood")
                || (suffix == "planks" && !id.contains(":stripped_")))
        {
            return Some(64);
        }
    }
    None
}

fn is_fence_or_door_item(id: &str) -> bool {
    let Some(name) = id.strip_prefix("minecraft:") else {
        return false;
    };
    if name == "nether_brick_fence" {
        return true;
    }
    let Some((family, metal_allowed)) = [
        ("_fence_gate", false),
        ("_fence", false),
        ("_trapdoor", true),
        ("_door", true),
    ]
    .into_iter()
    .find_map(|(suffix, metal)| name.strip_suffix(suffix).map(|family| (family, metal))) else {
        return false;
    };
    native_core::wood::Planks::ALL.into_iter().any(|wood| {
        wood.id()
            .strip_prefix("minecraft:")
            .and_then(|name| name.strip_suffix("_planks"))
            == Some(family)
    }) || metal_allowed
        && matches!(
            family,
            "iron"
                | "copper"
                | "exposed_copper"
                | "weathered_copper"
                | "oxidized_copper"
                | "waxed_copper"
                | "waxed_exposed_copper"
                | "waxed_weathered_copper"
                | "waxed_oxidized_copper"
        )
}

/// Default durability for the ordinary tool families implemented above.
pub fn ordinary_item_default_durability(id: &str) -> Option<u32> {
    if id == "minecraft:shears" {
        return Some(238);
    }
    if id == "minecraft:wolf_armor" {
        return Some(64);
    }
    if ordinary_item_default_max(id) != Some(1) {
        return None;
    }
    let (material, kind) = id.strip_prefix("minecraft:")?.split_once('_')?;
    if !TOOL_KINDS.contains(&kind) && kind != "spear" {
        return None;
    }
    Some(match material {
        "wooden" => 59,
        "stone" => 131,
        "copper" => 190,
        "iron" => 250,
        "golden" => 32,
        "diamond" => 1561,
        "netherite" => 2031,
        _ => return None,
    })
}

/// Resolve a saved patch only when its effects on ordinary slot operations are
/// known. Other component patches remain intact in an unresolved stack.
pub fn saved_item_max(id: &str, components: &Tag) -> Option<u32> {
    let default = ordinary_item_default_max(id)?;
    if matches!(id, "minecraft:chest" | "minecraft:trapped_chest")
        && crate::saved_chest::placed_item_components(components).is_ok()
    {
        return Some(default);
    }
    let Tag::Compound(entries) = components else {
        return None;
    };
    let mut max = default;
    let mut seen = 0_u64;
    for (name, value) in entries {
        let flag = if name.matches("minecraft:max_stack_size") {
            max = value
                .as_java_int()
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| (1..=99).contains(value))?;
            1
        } else if name.matches("minecraft:damage")
            && (ordinary_item_default_durability(id).is_some() || id == "minecraft:shield")
        {
            if !matches!(value, Tag::Int(damage) if *damage >= 0) {
                return None;
            }
            2
        } else if (is_banner_item(id) || id == "minecraft:shield")
            && name.matches("minecraft:banner_patterns")
        {
            if !valid_banner_patterns(value) {
                return None;
            }
            262144
        } else if (is_banner_item(id) || id == "minecraft:shield")
            && name.matches("minecraft:custom_name")
        {
            if !matches!(value, Tag::String(_) | Tag::Compound(_) | Tag::List { .. }) {
                return None;
            }
            1048576
        } else if (is_banner_item(id) || id == "minecraft:shield")
            && name.matches("!minecraft:banner_patterns")
        {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            524288
        } else if id == "minecraft:shield" && name.matches("minecraft:base_color") {
            if !valid_base_color(value) {
                return None;
            }
            1_u64 << 36
        } else if id == "minecraft:shield" && name.matches("!minecraft:base_color") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            1_u64 << 37
        } else if id == "minecraft:shield" && name.matches("!minecraft:blocks_attacks") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            1_u64 << 38
        } else if matches!(id, "minecraft:potion" | "minecraft:tipped_arrow")
            && name.matches("minecraft:potion_contents")
        {
            crate::survival::inventory_potion_contents(components)?;
            65536
        } else if matches!(id, "minecraft:potion" | "minecraft:tipped_arrow")
            && name.matches("minecraft:potion_duration_scale")
        {
            let scale = crate::player_data::numeric_double(value)? as f32;
            if !scale.is_finite() || scale < 0.0 {
                return None;
            }
            2097152
        } else if matches!(id, "minecraft:potion" | "minecraft:tipped_arrow")
            && name.matches("!minecraft:potion_duration_scale")
        {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            4194304
        } else if name.matches("minecraft:custom_data") {
            if !matches!(value, Tag::Compound(_)) {
                return None;
            }
            4
        } else if name.matches("minecraft:break_sound") {
            crate::consume_particles::break_sound_id(value)?;
            8388608
        } else if name.matches("!minecraft:break_sound") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            16777216
        } else if name.matches("minecraft:damage_resistant") {
            if !crate::items::valid_damage_resistance_component(value) {
                return None;
            }
            33554432
        } else if name.matches("!minecraft:damage_resistant") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            67108864
        } else if name.matches("minecraft:attack_animation") {
            if !crate::animation::valid_swing_component(value) {
                return None;
            }
            134217728
        } else if name.matches("!minecraft:attack_animation") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            268435456
        } else if name.matches("minecraft:interact_animation") {
            if !crate::animation::valid_swing_component(value) {
                return None;
            }
            536870912
        } else if name.matches("!minecraft:interact_animation") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            1073741824
        } else if name.matches("!minecraft:piercing_weapon") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            2147483648
        } else if name.matches("minecraft:minimum_attack_charge") {
            if !crate::combat::valid_minimum_charge(value) {
                return None;
            }
            1_u64 << 32
        } else if name.matches("!minecraft:minimum_attack_charge") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            1_u64 << 33
        } else if name.matches("minecraft:attack_range") {
            crate::attack_range::AttackRange::parse(value)?;
            1_u64 << 34
        } else if name.matches("!minecraft:attack_range") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            1_u64 << 35
        } else if name.matches("minecraft:dyed_color") {
            value.as_java_int()?;
            131072
        } else if name.matches("minecraft:enchantment_glint_override") {
            if !matches!(value, Tag::Byte(0 | 1)) {
                return None;
            }
            8
        } else if name.matches("!minecraft:enchantment_glint_override") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            16
        } else if name.matches("!minecraft:tool") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            64
        } else if name.matches("minecraft:tool") {
            crate::custom_tool::Tool::parse(value)?;
            128
        } else if id == "minecraft:compass" && name.matches("minecraft:lodestone_tracker") {
            crate::lodestone::Tracker::parse(value)?;
            256
        } else if id == "minecraft:compass" && name.matches("!minecraft:lodestone_tracker") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            512
        } else if name.matches("minecraft:food") {
            crate::survival::custom_food(value)?;
            1024
        } else if name.matches("!minecraft:food") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            2048
        } else if name.matches("minecraft:consumable") {
            crate::survival::custom_consumable_ticks(value)?;
            4096
        } else if name.matches("!minecraft:consumable") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            8192
        } else if name.matches("minecraft:use_remainder") {
            // BlockItem.place uses ItemStack.consume, which does not apply
            // USE_REMAINDER. Food applies it separately when eating completes.
            // Other item use paths still need their own verification.
            if crate::survival::ordinary_food(id).is_none()
                && native_world::Block::from_item_id(id).is_none()
            {
                return None;
            }
            crate::survival::parse_use_remainder(value)?;
            16384
        } else if name.matches("!minecraft:use_remainder") {
            if !matches!(value, Tag::Compound(fields) if fields.is_empty()) {
                return None;
            }
            32768
        } else if id == "minecraft:shield" && name.matches("minecraft:enchantments") {
            if !crate::equippable::valid_enchantments(value) {
                return None;
            }
            32
        } else if name.matches("minecraft:enchantments")
            && ordinary_item_default_durability(id).is_some()
        {
            let Tag::Compound(fields) = value else {
                return None;
            };
            let mut enchantments = 0_u8;
            for (name, level) in fields {
                let flag = if name.matches("minecraft:efficiency") {
                    1
                } else if name.matches("minecraft:unbreaking") {
                    2
                } else if name.matches("minecraft:silk_touch") {
                    4
                } else if name.matches("minecraft:fortune") {
                    8
                } else {
                    return None;
                };
                if !matches!(level, Tag::Int(1..=255)) || enchantments & flag != 0 {
                    return None;
                }
                enchantments |= flag;
            }
            32
        } else {
            return None;
        };
        if seen & flag != 0 {
            return None;
        }
        seen |= flag;
    }
    if seen & 24 == 24 {
        return None;
    }
    if seen & 192 == 192 {
        return None;
    }
    if seen & 768 == 768 {
        return None;
    }
    if seen & (262144 | 524288) == (262144 | 524288) {
        return None;
    }
    if seen & (2097152 | 4194304) == (2097152 | 4194304) {
        return None;
    }
    if seen & (8388608 | 16777216) == (8388608 | 16777216) {
        return None;
    }
    if seen & (33554432 | 67108864) == (33554432 | 67108864) {
        return None;
    }
    if seen & (134217728 | 268435456) == (134217728 | 268435456)
        || seen & (536870912 | 1073741824) == (536870912 | 1073741824)
    {
        return None;
    }
    if seen & 3072 == 3072 || seen & 12288 == 12288 || seen & 49152 == 49152 {
        return None;
    }
    if seen & (3_u64 << 32) == (3_u64 << 32) {
        return None;
    }
    if seen & (3_u64 << 34) == (3_u64 << 34) {
        return None;
    }
    if seen & (3_u64 << 36) == (3_u64 << 36) {
        return None;
    }
    // Durable item prototypes require special stackability rules when their
    // maximum is changed; retain those patches until those rules exist.
    if default == 1 && max != 1 {
        return None;
    }
    Some(max)
}

/// The caller evaluates item- and player-specific slot rules before the click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotRules {
    pub max_count: u32,
    pub may_take: bool,
    pub accepts_carried: bool,
    pub accepts_existing: bool,
}

impl SlotRules {
    pub const STANDARD: Self = Self {
        max_count: 99,
        may_take: true,
        accepts_carried: true,
        accepts_existing: true,
    };
}

/// Performs a basic primary/secondary slot click. Returns whether stacks changed.
/// Does not run item-specific overrides, crafting effects, dropping, or callbacks.
pub fn pickup(
    slot: &mut Option<ItemStack>,
    cursor: &mut Option<ItemStack>,
    button: ClickButton,
    rules: SlotRules,
) -> bool {
    if slot.as_ref().is_some_and(|item| item.max_count.is_none())
        || cursor.as_ref().is_some_and(|item| item.max_count.is_none())
    {
        return false;
    }
    let mut current = slot.take();
    let mut held = cursor.take();
    let changed = match (&mut current, &mut held) {
        (None, Some(item)) if rules.accepts_carried => {
            let requested = if button == ClickButton::Primary {
                item.count
            } else {
                1
            };
            let amount = requested
                .min(item.count)
                .min(item.max_count.expect("resolved stack"))
                .min(rules.max_count);
            if amount == 0 {
                false
            } else {
                let mut placed = item.clone();
                placed.count = amount;
                item.count -= amount;
                current = Some(placed);
                true
            }
        }
        (Some(item), None) if rules.may_take => {
            let amount = if button == ClickButton::Primary {
                item.count
            } else {
                item.count.div_ceil(2)
            };
            let mut taken = item.clone();
            taken.count = amount;
            item.count -= amount;
            held = Some(taken);
            true
        }
        (Some(item), Some(carried)) if rules.may_take => {
            if rules.accepts_carried {
                if item.same_item_and_components(carried) {
                    let requested = if button == ClickButton::Primary {
                        carried.count
                    } else {
                        1
                    };
                    let room = carried
                        .max_count
                        .expect("resolved stack")
                        .min(rules.max_count)
                        .saturating_sub(item.count);
                    let amount = requested.min(carried.count).min(room);
                    item.count += amount;
                    carried.count -= amount;
                    amount != 0
                } else if carried.count
                    <= carried
                        .max_count
                        .expect("resolved stack")
                        .min(rules.max_count)
                {
                    std::mem::swap(item, carried);
                    true
                } else {
                    false
                }
            } else if item.same_item_and_components(carried) {
                let room = carried
                    .max_count
                    .expect("resolved stack")
                    .saturating_sub(carried.count);
                if !rules.accepts_existing && room < item.count {
                    false
                } else {
                    let amount = item.count.min(room);
                    item.count -= amount;
                    carried.count += amount;
                    amount != 0
                }
            } else {
                false
            }
        }
        _ => false,
    };
    *slot = current.filter(|item| item.count != 0);
    *cursor = held.filter(|item| item.count != 0);
    changed
}

fn max_component_consistent(item: &ItemStack) -> bool {
    item.components
        .get("minecraft:max_stack_size")
        .is_none_or(|value| {
            value
                .as_java_int()
                .and_then(|value| u32::try_from(value).ok())
                == item.max_count
        })
}

fn banner_components_equal(a: &Tag, b: &Tag) -> bool {
    let (Tag::Compound(a), Tag::Compound(b)) = (a, b) else {
        return false;
    };
    let canonical = |fields: &Vec<(JavaString, Tag)>| {
        fields
            .iter()
            .filter(|(name, value)| {
                !(name.matches("minecraft:banner_patterns")
                    && matches!(value, Tag::List { values, .. } if values.is_empty()))
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    equal_compounds(&canonical(a), &canonical(b), true)
}

fn potion_components_equal(a: &Tag, b: &Tag) -> bool {
    if crate::survival::inventory_potion_contents(a).is_none()
        || crate::survival::inventory_potion_contents(b).is_none()
    {
        return false;
    }
    if !crate::survival::potion_contents_equal(a, b) {
        return false;
    }
    let (Tag::Compound(a), Tag::Compound(b)) = (a, b) else {
        return false;
    };
    let remaining = |fields: &Vec<(JavaString, Tag)>| {
        fields
            .iter()
            .filter(|(name, _)| !name.matches("minecraft:potion_contents"))
            .cloned()
            .collect::<Vec<_>>()
    };
    equal_compounds(&remaining(a), &remaining(b), true)
}

fn equal_compounds(a: &[(JavaString, Tag)], b: &[(JavaString, Tag)], ignore_max: bool) -> bool {
    fn unique(entries: &[(JavaString, Tag)]) -> impl Iterator<Item = &(JavaString, Tag)> {
        entries.iter().enumerate().filter_map(|(i, entry)| {
            (!entries[i + 1..].iter().any(|(key, _)| key == &entry.0)).then_some(entry)
        })
    }
    let relevant =
        |entry: &&(JavaString, Tag)| !ignore_max || !entry.0.matches("minecraft:max_stack_size");
    let mut count = 0;
    for (key, value) in unique(a).filter(relevant) {
        count += 1;
        let Some((_, other)) = unique(b).filter(relevant).find(|(name, _)| name == key) else {
            return false;
        };
        if !equal_tag(value, other) {
            return false;
        }
    }
    count == unique(b).filter(relevant).count()
}

// NBT compounds are maps in Java: field order is irrelevant and a duplicate key
// resolves to the last value. Preserve list order and Java's float bit semantics.
pub(crate) fn equal_tag(a: &Tag, b: &Tag) -> bool {
    match (a, b) {
        (Tag::Compound(a), Tag::Compound(b)) => equal_compounds(a, b, false),
        (
            Tag::List {
                element_type: a_type,
                values: a,
            },
            Tag::List {
                element_type: b_type,
                values: b,
            },
        ) => {
            a_type == b_type && a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal_tag(a, b))
        }
        (Tag::Float(a), Tag::Float(b)) => (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits(),
        (Tag::Double(a), Tag::Double(b)) => {
            (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits()
        }
        _ => a == b,
    }
}

/// Check conservation across inventories while allowing stacks to split, merge,
/// and move. Unknown prototypes can only match an identical saved stack.
pub(crate) fn validate_item_balance<'a>(
    before: impl IntoIterator<Item = &'a ItemStack>,
    after: impl IntoIterator<Item = &'a ItemStack>,
) -> anyhow::Result<()> {
    let mut groups: BTreeMap<&str, Vec<(&ItemStack, i64)>> = BTreeMap::new();
    for (item, direction) in before
        .into_iter()
        .map(|item| (item, 1_i64))
        .chain(after.into_iter().map(|item| (item, -1_i64)))
    {
        anyhow::ensure!(
            (1..=99).contains(&item.count()),
            "inventory contains an unsavable item count"
        );
        let groups = groups.entry(item.id()).or_default();
        let matching = groups.iter_mut().find(|(other, _)| {
            if item.max_count().is_none() {
                *other == item
            } else {
                other.same_item_and_components(item)
            }
        });
        if let Some((_, count)) = matching {
            *count = count
                .checked_add(direction * i64::from(item.count()))
                .ok_or_else(|| anyhow::anyhow!("item count overflow"))?;
        } else {
            groups.push((item, direction * i64::from(item.count())));
        }
    }
    anyhow::ensure!(
        groups.values().flatten().all(|(_, count)| *count == 0),
        "player and chest item totals changed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn banner_recipes(json: &'static str) -> CraftingRecipes {
        use native_resources::packs::{ResourceId, ResourceProvider};
        struct Pack(&'static str);
        impl ResourceProvider for Pack {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, folder: &str) -> anyhow::Result<Vec<ResourceId>> {
                if folder == "recipe" {
                    Ok(vec![ResourceId::parse("example:banner")?])
                } else {
                    Ok(vec![])
                }
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok((path == "data/example/recipe/banner.json").then(|| self.0.as_bytes().to_vec()))
            }
        }
        CraftingRecipes::load(&mut Pack(json)).unwrap()
    }

    #[test]
    fn clock_crafting_result_is_a_resolved_stack() {
        let recipes = banner_recipes(
            r##"{"type":"minecraft:crafting_shaped","pattern":[" # ","#X#"," # "],"key":{"#":"minecraft:gold_ingot","X":"minecraft:redstone"},"result":{"id":"minecraft:clock"}}"##,
        );
        let mut inventory = PlayerInventory::default();
        assert!(inventory.open_crafting_table(IVec3::ZERO));
        for slot in [1, 3, 5, 7] {
            assert!(inventory.set_slot(
                PlayerSlot::Crafting(slot),
                ItemStack::new("minecraft:gold_ingot".into(), 1, 64, Tag::Compound(vec![]))
            ));
        }
        assert!(inventory.set_slot(
            PlayerSlot::Crafting(4),
            ItemStack::new("minecraft:redstone".into(), 1, 64, Tag::Compound(vec![]))
        ));
        assert!(inventory.take_crafting_result(&recipes).unwrap().is_empty());
        let result = inventory.cursor().unwrap();
        assert_eq!(result.id(), "minecraft:clock");
        assert_eq!(result.max_count(), Some(64));
        assert_eq!(saved_item_max(result.id(), result.components()), Some(64));
        assert!(
            [1, 3, 4, 5, 7]
                .into_iter()
                .all(|slot| inventory.slot(PlayerSlot::Crafting(slot)).is_none())
        );
    }

    fn test_banner(color: &str, layers: usize, count: u32) -> ItemStack {
        use native_persistence::nbt::TagType;
        let mut components = Vec::new();
        if layers > 0 {
            components.push((
                "minecraft:banner_patterns".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: (0..layers)
                        .map(|index| {
                            Tag::Compound(vec![
                                (
                                    "pattern".into(),
                                    Tag::String("minecraft:stripe_bottom".into()),
                                ),
                                (
                                    "color".into(),
                                    Tag::String(if index % 2 == 0 { "red" } else { "blue" }.into()),
                                ),
                            ])
                        })
                        .collect(),
                },
            ));
            components.push((
                "minecraft:custom_name".into(),
                Tag::String("Patterned banner".into()),
            ));
            components.push((
                "minecraft:custom_data".into(),
                Tag::Compound(vec![("example".into(), Tag::Int(42))]),
            ));
        }
        ItemStack::new(
            format!("minecraft:{color}_banner"),
            count,
            16,
            Tag::Compound(components),
        )
        .unwrap()
    }

    #[test]
    fn banner_copy_keeps_original_and_uses_recipe_result() {
        let recipes = banner_recipes(
            r#"{"type":"minecraft:crafting_special_bannerduplicate","banner":"minecraft:white_banner","result":{"id":"minecraft:white_banner","count":2}}"#,
        );
        let mut inventory = PlayerInventory::default();
        assert!(inventory.toggle());
        let original = test_banner("white", 3, 4);
        assert!(inventory.set_slot(PlayerSlot::Crafting(0), Some(original.clone())));
        assert!(inventory.set_slot(PlayerSlot::Crafting(3), Some(test_banner("white", 0, 3))));
        inventory.refresh_crafting(&recipes);
        let preview = inventory.slot(PlayerSlot::CraftResult).unwrap();
        assert_eq!(preview.count(), 2);
        assert!(preview.same_item_and_components(&original));
        assert!(inventory.take_crafting_result(&recipes).unwrap().is_empty());
        assert_eq!(inventory.slot(PlayerSlot::Crafting(0)), Some(&original));
        assert_eq!(inventory.slot(PlayerSlot::Crafting(3)).unwrap().count(), 2);
        assert_eq!(inventory.cursor().unwrap().count(), 2);

        let mut quick = PlayerInventory::default();
        assert!(quick.open_crafting_table(IVec3::ZERO));
        assert!(quick.set_slot(PlayerSlot::Crafting(0), Some(original.clone())));
        assert!(quick.set_slot(PlayerSlot::Crafting(8), Some(test_banner("white", 0, 3))));
        assert!(quick.quick_crafting_result(&recipes).unwrap().is_empty());
        assert_eq!(quick.slot(PlayerSlot::Crafting(0)), Some(&original));
        assert!(quick.slot(PlayerSlot::Crafting(8)).is_none());
        let output = quick.slot(PlayerSlot::Storage(8)).unwrap();
        assert_eq!(output.count(), 6);
        assert!(output.same_item_and_components(&original));

        let mut pointer = PlayerInventory::default();
        assert!(pointer.toggle());
        assert!(pointer.set_slot(PlayerSlot::Crafting(0), Some(original.clone())));
        assert!(pointer.set_slot(PlayerSlot::Crafting(3), Some(test_banner("white", 0, 1))));
        pointer.refresh_crafting(&recipes);
        let mut pointer = Arc::new(pointer);
        let drops = crate::inventory_pointer(
            &mut pointer,
            Some(&recipes),
            InventoryPointerEvent::Press {
                target: InventoryPointerTarget::Slot(PlayerSlot::CraftResult),
                button: ClickButton::Primary,
                shift: false,
            },
            false,
        );
        assert!(drops.is_empty());
        assert_eq!(pointer.slot(PlayerSlot::Crafting(0)), Some(&original));
        assert!(pointer.slot(PlayerSlot::Crafting(3)).is_none());
        assert_eq!(pointer.cursor().unwrap().count(), 2);

        let mut moved_source = PlayerInventory::default();
        assert!(moved_source.toggle());
        assert!(moved_source.set_slot(PlayerSlot::Crafting(0), Some(original.clone())));
        assert!(moved_source.set_slot(PlayerSlot::Crafting(3), Some(test_banner("white", 0, 1))));
        moved_source.refresh_crafting(&recipes);
        assert!(moved_source.set_slot(PlayerSlot::Crafting(0), Some(test_banner("white", 0, 1))));
        assert!(moved_source.set_slot(PlayerSlot::Crafting(3), Some(original.clone())));
        moved_source.refresh_crafting(&recipes);
        assert!(
            moved_source
                .take_crafting_result(&recipes)
                .unwrap()
                .is_empty()
        );
        assert!(moved_source.slot(PlayerSlot::Crafting(0)).is_none());
        assert_eq!(moved_source.slot(PlayerSlot::Crafting(3)), Some(&original));
    }

    #[test]
    fn banner_copy_rejects_invalid_inputs_and_unhandled_result_components() {
        let recipes = banner_recipes(
            r#"{"type":"minecraft:crafting_special_bannerduplicate","banner":"minecraft:white_banner","result":{"id":"minecraft:white_banner"}}"#,
        );
        for (first, second) in [(0, 0), (1, 1), (7, 0), (0, 7)] {
            let mut inventory = PlayerInventory::default();
            assert!(inventory.toggle());
            assert!(inventory.set_slot(
                PlayerSlot::Crafting(0),
                Some(test_banner("white", first, 1))
            ));
            assert!(inventory.set_slot(
                PlayerSlot::Crafting(3),
                Some(test_banner("white", second, 1))
            ));
            inventory.refresh_crafting(&recipes);
            assert!(
                inventory.slot(PlayerSlot::CraftResult).is_none(),
                "{first} {second}"
            );
        }
        let mut mixed = PlayerInventory::default();
        assert!(mixed.toggle());
        assert!(mixed.set_slot(PlayerSlot::Crafting(0), Some(test_banner("white", 1, 1))));
        assert!(mixed.set_slot(PlayerSlot::Crafting(3), Some(test_banner("black", 0, 1))));
        mixed.refresh_crafting(&recipes);
        assert!(mixed.slot(PlayerSlot::CraftResult).is_none());

        let unsupported = banner_recipes(
            r#"{"type":"minecraft:crafting_special_bannerduplicate","banner":"minecraft:white_banner","result":{"id":"minecraft:white_banner","components":{"minecraft:lore":["unhandled"]}}}"#,
        );
        assert!(mixed.set_slot(PlayerSlot::Crafting(3), Some(test_banner("white", 0, 1))));
        mixed.refresh_crafting(&unsupported);
        assert!(mixed.slot(PlayerSlot::CraftResult).is_none());
    }

    #[test]
    fn shield_decoration_preserves_target_components_and_consumes_both_inputs() {
        let recipes = banner_recipes(
            r#"{"type":"minecraft:crafting_special_shielddecoration","banner":"minecraft:red_banner","target":"minecraft:shield","result":{"id":"minecraft:shield"}}"#,
        );
        let banner = test_banner("red", 3, 4);
        let shield = ItemStack::new(
            "minecraft:shield".into(),
            1,
            1,
            Tag::Compound(vec![
                ("minecraft:damage".into(), Tag::Int(11)),
                ("minecraft:base_color".into(), Tag::String("blue".into())),
                (
                    "minecraft:custom_name".into(),
                    Tag::String("Shield name".into()),
                ),
                (
                    "minecraft:custom_data".into(),
                    Tag::Compound(vec![("example".into(), Tag::Int(42))]),
                ),
                (
                    "minecraft:enchantments".into(),
                    Tag::Compound(vec![("minecraft:unbreaking".into(), Tag::Int(2))]),
                ),
            ]),
        )
        .unwrap();
        let mut inventory = PlayerInventory::default();
        assert!(inventory.toggle());
        assert!(inventory.set_slot(PlayerSlot::Crafting(0), Some(banner.clone())));
        assert!(inventory.set_slot(PlayerSlot::Crafting(3), Some(shield.clone())));
        inventory.refresh_crafting(&recipes);
        let output = inventory.slot(PlayerSlot::CraftResult).unwrap().clone();
        assert_eq!(
            output.components().get("minecraft:base_color"),
            Some(&Tag::String("red".into()))
        );
        assert_eq!(
            output.components().get("minecraft:banner_patterns"),
            banner.components().get("minecraft:banner_patterns")
        );
        for key in [
            "minecraft:damage",
            "minecraft:custom_name",
            "minecraft:custom_data",
            "minecraft:enchantments",
        ] {
            assert_eq!(
                output.components().get(key),
                shield.components().get(key),
                "{key}"
            );
        }
        assert_eq!(saved_item_max(output.id(), output.components()), Some(1));
        assert!(inventory.take_crafting_result(&recipes).unwrap().is_empty());
        assert_eq!(inventory.slot(PlayerSlot::Crafting(0)).unwrap().count(), 3);
        assert!(inventory.slot(PlayerSlot::Crafting(3)).is_none());
        assert_eq!(inventory.cursor(), Some(&output));

        let mut quick = PlayerInventory::default();
        assert!(quick.open_crafting_table(IVec3::ZERO));
        assert!(quick.set_slot(PlayerSlot::Crafting(1), Some(shield)));
        assert!(quick.set_slot(PlayerSlot::Crafting(8), Some(banner)));
        assert!(quick.quick_crafting_result(&recipes).unwrap().is_empty());
        assert!(quick.slot(PlayerSlot::Crafting(1)).is_none());
        assert_eq!(quick.slot(PlayerSlot::Crafting(8)).unwrap().count(), 3);
        assert!((0..36).any(|i| quick.slot(PlayerSlot::Storage(i)) == Some(&output)));
    }

    #[test]
    fn shield_decoration_rejects_patterned_targets_and_invalid_components() {
        let recipes = banner_recipes(
            r#"{"type":"minecraft:crafting_special_shielddecoration","banner":"minecraft:red_banner","target":"minecraft:shield","result":{"id":"minecraft:shield"}}"#,
        );
        let patterns = test_banner("white", 1, 1)
            .components
            .get("minecraft:banner_patterns")
            .unwrap()
            .clone();
        let mut inventory = PlayerInventory::default();
        assert!(inventory.toggle());
        assert!(inventory.set_slot(PlayerSlot::Crafting(0), Some(test_banner("red", 1, 1))));
        let patterned = ItemStack::new(
            "minecraft:shield".into(),
            1,
            1,
            Tag::Compound(vec![("minecraft:banner_patterns".into(), patterns)]),
        )
        .unwrap();
        assert!(inventory.set_slot(PlayerSlot::Crafting(3), Some(patterned)));
        inventory.refresh_crafting(&recipes);
        assert!(inventory.slot(PlayerSlot::CraftResult).is_none());
        for components in [
            Tag::Compound(vec![(
                "minecraft:base_color".into(),
                Tag::String("unknown".into()),
            )]),
            Tag::Compound(vec![("minecraft:banner_patterns".into(), Tag::Int(1))]),
            Tag::Compound(vec![
                ("minecraft:base_color".into(), Tag::String("red".into())),
                ("!minecraft:base_color".into(), Tag::Compound(vec![])),
            ]),
        ] {
            assert_eq!(saved_item_max("minecraft:shield", &components), None);
        }
    }

    #[test]
    fn shield_crafting_and_decoration_apply_result_template_in_order() {
        let shield_recipe = banner_recipes(
            r#"{"type":"minecraft:crafting_shaped","pattern":["PIP","PPP"," P "],"key":{"P":"minecraft:oak_planks","I":"minecraft:iron_ingot"},"result":{"id":"minecraft:shield"}}"#,
        );
        let mut inventory = PlayerInventory::default();
        assert!(inventory.open_crafting_table(IVec3::ZERO));
        for (slot, id) in [
            (0, "minecraft:oak_planks"),
            (1, "minecraft:iron_ingot"),
            (2, "minecraft:oak_planks"),
            (3, "minecraft:oak_planks"),
            (4, "minecraft:oak_planks"),
            (5, "minecraft:oak_planks"),
            (7, "minecraft:oak_planks"),
        ] {
            let item = ItemStack::new(id.into(), 1, 64, Tag::Compound(vec![])).unwrap();
            assert!(inventory.set_slot(PlayerSlot::Crafting(slot), Some(item)));
        }
        inventory.refresh_crafting(&shield_recipe);
        let shield = inventory.slot(PlayerSlot::CraftResult).unwrap().clone();
        assert_eq!(shield.id(), "minecraft:shield");
        assert!(
            inventory
                .take_crafting_result(&shield_recipe)
                .unwrap()
                .is_empty()
        );
        assert_eq!(inventory.cursor(), Some(&shield));

        let decoration = banner_recipes(
            r#"{"type":"minecraft:crafting_special_shielddecoration","banner":"minecraft:red_banner","target":"minecraft:shield","result":{"id":"minecraft:shield","components":{"minecraft:custom_name":"Template","minecraft:base_color":"green","minecraft:banner_patterns":[{"pattern":"minecraft:cross","color":"blue"}]}}}"#,
        );
        let banner = test_banner("red", 1, 1);
        let mut inventory = PlayerInventory::default();
        assert!(inventory.toggle());
        assert!(inventory.set_slot(PlayerSlot::Crafting(0), Some(banner.clone())));
        assert!(inventory.set_slot(PlayerSlot::Crafting(1), Some(shield)));
        inventory.refresh_crafting(&decoration);
        let decorated = inventory.slot(PlayerSlot::CraftResult).unwrap();
        assert_eq!(
            decorated.components().get("minecraft:custom_name"),
            Some(&Tag::String("Template".into()))
        );
        assert_eq!(
            decorated.components().get("minecraft:base_color"),
            Some(&Tag::String("red".into()))
        );
        assert_eq!(
            decorated.components().get("minecraft:banner_patterns"),
            banner.components().get("minecraft:banner_patterns")
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn shield_decoration_matches_java_recipe_and_remainders() -> anyhow::Result<()> {
        use native_resources::packs::ResourceStack;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let recipes = CraftingRecipes::load(&mut ResourceStack::open(&game)?)?;
        let rows = crate::worldgen::java_worldgen_test_results(
            "ShieldDecorationOracle",
            include_str!("../tests/java/ShieldDecorationOracle.java"),
            &[],
        );
        assert_eq!(rows.len(), 1024);
        for row in rows {
            let fields = row.split_whitespace().collect::<Vec<_>>();
            assert_eq!(fields[0], "S");
            let color = fields[1];
            let width: usize = fields[2].parse()?;
            let layers: usize = fields[3].parse()?;
            let target_layers: usize = fields[4].parse()?;
            let colored: bool = fields[5].parse()?;
            let reversed: bool = fields[6].parse()?;
            let matches: bool = fields[7].parse()?;
            let mut target_fields = vec![
                ("minecraft:damage".into(), Tag::Int(11)),
                (
                    "minecraft:custom_name".into(),
                    Tag::String("Shield name".into()),
                ),
                (
                    "minecraft:custom_data".into(),
                    Tag::Compound(vec![("example".into(), Tag::Int(42))]),
                ),
            ];
            if target_layers != 0 {
                let patterns = test_banner("white", target_layers, 1)
                    .components
                    .get("minecraft:banner_patterns")
                    .unwrap()
                    .clone();
                target_fields.push(("minecraft:banner_patterns".into(), patterns));
            }
            if colored {
                target_fields.push(("minecraft:base_color".into(), Tag::String("blue".into())));
            }
            let target = ItemStack::new(
                "minecraft:shield".into(),
                1,
                1,
                Tag::Compound(target_fields),
            )
            .unwrap();
            let mut inventory = PlayerInventory::default();
            if width == 2 {
                assert!(inventory.toggle());
            } else {
                assert!(inventory.open_crafting_table(IVec3::ZERO));
            }
            let last = (width * width - 1) as u8;
            let (banner_slot, target_slot) = if reversed { (last, 0) } else { (0, last) };
            assert!(inventory.set_slot(
                PlayerSlot::Crafting(banner_slot),
                Some(test_banner(color, layers, 4))
            ));
            assert!(inventory.set_slot(PlayerSlot::Crafting(target_slot), Some(target)));
            inventory.refresh_crafting(&recipes);
            let result = inventory.slot(PlayerSlot::CraftResult);
            assert_eq!(result.is_some(), matches, "{row}");
            if !matches {
                continue;
            }
            let result = result.unwrap();
            assert!(
                matches!(result.components().get("minecraft:base_color"), Some(Tag::String(value)) if value.matches(fields[8])),
                "{row}"
            );
            let result_layers = match result.components().get("minecraft:banner_patterns") {
                Some(Tag::List { values, .. }) => values.len(),
                None => 0,
                _ => anyhow::bail!("invalid output patterns"),
            };
            assert_eq!(result_layers, fields[9].parse::<usize>()?, "{row}");
            assert_eq!(
                result
                    .components()
                    .get("minecraft:damage")
                    .and_then(Tag::as_java_int),
                Some(fields[10].parse::<i32>()?),
                "{row}"
            );
            assert!(
                matches!(result.components().get("minecraft:custom_name"), Some(Tag::String(value)) if value.to_string_lossy().replace(' ', "_") == fields[11]),
                "{row}"
            );
            assert_eq!(
                result.components().get("minecraft:custom_data").is_some(),
                fields[12].parse::<bool>()?,
                "{row}"
            );
            assert!(inventory.take_crafting_result(&recipes).unwrap().is_empty());
            assert_eq!(
                inventory
                    .slot(PlayerSlot::Crafting(banner_slot))
                    .unwrap()
                    .count(),
                3 + fields[13].parse::<u32>()?,
                "{row}"
            );
            assert_eq!(
                inventory
                    .slot(PlayerSlot::Crafting(target_slot))
                    .map_or(0, ItemStack::count),
                fields[14].parse::<u32>()?,
                "{row}"
            );
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn banner_copy_matches_java_recipe_and_remainders() -> anyhow::Result<()> {
        use native_resources::packs::ResourceStack;

        const TEMPLATES: [&str; 4] = [
            r#"{"type":"minecraft:crafting_special_bannerduplicate","banner":"minecraft:white_banner","result":{"id":"minecraft:red_banner","count":2}}"#,
            r#"{"type":"minecraft:crafting_special_bannerduplicate","banner":"minecraft:white_banner","result":{"id":"minecraft:red_banner","count":2,"components":{"minecraft:custom_name":"Template","minecraft:max_stack_size":2}}}"#,
            r#"{"type":"minecraft:crafting_special_bannerduplicate","banner":"minecraft:white_banner","result":{"id":"minecraft:red_banner","count":2,"components":{"minecraft:banner_patterns":[{"pattern":"minecraft:cross","color":"blue"},{"pattern":"minecraft:cross","color":"blue"}]}}}"#,
            r#"{"type":"minecraft:crafting_special_bannerduplicate","banner":"minecraft:white_banner","result":{"id":"minecraft:red_banner","count":2,"components":{"!minecraft:banner_patterns":{},"!minecraft:custom_name":{}}}}"#,
        ];
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let recipes = CraftingRecipes::load(&mut ResourceStack::open(&game)?)?;
        let rows = crate::worldgen::java_worldgen_test_results(
            "BannerDuplicateOracle",
            include_str!("../tests/java/BannerDuplicateOracle.java"),
            &[],
        );
        assert_eq!(rows.len(), 4_116);
        for row in rows {
            let fields = row.split_whitespace().collect::<Vec<_>>();
            if fields[0] == "T" {
                let mode: usize = fields[1].parse()?;
                let recipes = banner_recipes(TEMPLATES[mode]);
                let mut inventory = PlayerInventory::default();
                assert!(inventory.toggle());
                let original = test_banner("white", 1, 4);
                assert!(inventory.set_slot(PlayerSlot::Crafting(0), Some(original.clone())));
                assert!(
                    inventory.set_slot(PlayerSlot::Crafting(1), Some(test_banner("white", 0, 4)))
                );
                inventory.refresh_crafting(&recipes);
                let result = inventory.slot(PlayerSlot::CraftResult).unwrap();
                assert_eq!(result.id(), fields[2], "{row}");
                assert_eq!(result.count(), fields[3].parse::<u32>()?, "{row}");
                assert_eq!(result.max_count(), Some(fields[4].parse::<u32>()?), "{row}");
                let patterns = result.components().get("minecraft:banner_patterns");
                assert_eq!(patterns.is_some(), fields[5].parse::<bool>()?, "{row}");
                let name = match result.components().get("minecraft:custom_name") {
                    Some(Tag::String(value)) => value.to_string_lossy().replace(' ', "_"),
                    None => "-".into(),
                    _ => anyhow::bail!("unexpected banner name"),
                };
                assert_eq!(name, fields[6], "{row}");
                let count = match patterns {
                    Some(Tag::List { values, .. }) => values.len(),
                    None => 0,
                    _ => anyhow::bail!("unexpected banner patterns"),
                };
                assert_eq!(count, fields[7].parse::<usize>()?, "{row}");
                assert_eq!(
                    result.components().get("minecraft:custom_data").is_some(),
                    fields[8].parse::<bool>()?,
                    "{row}"
                );
                assert!(inventory.take_crafting_result(&recipes).unwrap().is_empty());
                assert_eq!(
                    inventory.slot(PlayerSlot::Crafting(0)),
                    Some(&original),
                    "{row}"
                );
                continue;
            }
            if fields[0] == "M" {
                let color = fields[1];
                let other = if color == "black" { "white" } else { "black" };
                let mut inventory = PlayerInventory::default();
                assert!(inventory.toggle());
                assert!(
                    inventory.set_slot(PlayerSlot::Crafting(0), Some(test_banner(color, 1, 1)))
                );
                assert!(
                    inventory.set_slot(PlayerSlot::Crafting(1), Some(test_banner(other, 0, 1)))
                );
                inventory.refresh_crafting(&recipes);
                assert_eq!(
                    inventory.slot(PlayerSlot::CraftResult).is_some(),
                    fields[2].parse::<bool>()?,
                    "{row}"
                );
                continue;
            }
            assert_eq!(fields[0], "B");
            let color = fields[1];
            let width: usize = fields[2].parse()?;
            let first: usize = fields[3].parse()?;
            let second: usize = fields[4].parse()?;
            let count: u32 = fields[5].parse()?;
            let matches: bool = fields[6].parse()?;
            let expected_count: u32 = fields[7].parse()?;
            let copied: bool = fields[8].parse()?;
            let remainder_first: u32 = fields[9].parse()?;
            let remainder_second: u32 = fields[10].parse()?;
            let mut inventory = PlayerInventory::default();
            if width == 2 {
                assert!(inventory.toggle());
            } else {
                assert!(inventory.open_crafting_table(IVec3::ZERO));
            }
            let last = (width * width - 1) as u8;
            let first_item = test_banner(color, first, count);
            let second_item = test_banner(color, second, count);
            assert!(inventory.set_slot(PlayerSlot::Crafting(0), Some(first_item.clone())));
            assert!(inventory.set_slot(PlayerSlot::Crafting(last), Some(second_item.clone())));
            inventory.refresh_crafting(&recipes);
            let output = inventory.slot(PlayerSlot::CraftResult);
            assert_eq!(output.is_some(), matches, "{row}");
            if !matches {
                continue;
            }
            let output = output.unwrap();
            assert_eq!(output.count(), expected_count, "{row}");
            let source = if first > 0 && first <= 6 {
                &first_item
            } else {
                &second_item
            };
            assert_eq!(output.same_item_and_components(source), copied, "{row}");
            assert!(
                inventory.take_crafting_result(&recipes).unwrap().is_empty(),
                "{row}"
            );
            let remaining = |slot| {
                inventory
                    .slot(PlayerSlot::Crafting(slot))
                    .map_or(0, ItemStack::count)
            };
            assert_eq!(remaining(0), count - 1 + remainder_first, "{row}");
            assert_eq!(remaining(last), count - 1 + remainder_second, "{row}");
            assert!(
                inventory.cursor().unwrap().same_item_and_components(source),
                "{row}"
            );
        }
        Ok(())
    }

    fn honey_recipes() -> CraftingRecipes {
        use native_resources::packs::{ResourceId, ResourceProvider};
        struct Pack;
        impl ResourceProvider for Pack {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, folder: &str) -> anyhow::Result<Vec<ResourceId>> {
                if folder == "recipe" {
                    Ok(vec![ResourceId::parse("example:honey")?])
                } else {
                    Ok(vec![])
                }
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok((path == "data/example/recipe/honey.json").then(|| br###"{"type":"minecraft:crafting_shaped","pattern":["##","##"],"key":{"#":"minecraft:honey_bottle"},"result":{"id":"minecraft:honey_block"}}"###.to_vec()))
            }
        }
        CraftingRecipes::load(&mut Pack).unwrap()
    }

    fn honey_grid(count: u32, storage: u8) -> PlayerInventory {
        let mut inventory = PlayerInventory::default();
        assert!(inventory.toggle());
        let item =
            |id: &str, count, max| ItemStack::new(id.into(), count, max, Tag::Compound(vec![]));
        for index in 0..4 {
            assert!(inventory.set_slot(
                PlayerSlot::Crafting(index),
                item("minecraft:honey_bottle", count, 16)
            ));
        }
        if storage != 0 {
            for index in 0..36 {
                assert!(
                    inventory.set_slot(PlayerSlot::Storage(index), item("minecraft:dirt", 64, 64))
                );
            }
        }
        if storage == 1 {
            assert!(inventory.set_slot(
                PlayerSlot::Storage(0),
                item("minecraft:glass_bottle", 63, 64)
            ));
        }
        inventory
    }

    #[test]
    fn crafting_returns_bottles_to_grid_inventory_and_drops() {
        let recipes = honey_recipes();
        let mut single = honey_grid(1, 2);
        assert!(single.take_crafting_result(&recipes).unwrap().is_empty());
        for index in 0..4 {
            assert_eq!(
                single.slot(PlayerSlot::Crafting(index)).unwrap().id(),
                "minecraft:glass_bottle"
            );
        }
        assert_eq!(single.cursor().unwrap().id(), "minecraft:honey_block");

        let mut stacked = honey_grid(2, 1);
        let drops = stacked.take_crafting_result(&recipes).unwrap();
        assert_eq!(stacked.slot(PlayerSlot::Storage(0)).unwrap().count(), 64);
        assert_eq!(drops.len(), 3);
        assert!(
            drops
                .iter()
                .all(|item| item.id() == "minecraft:glass_bottle" && item.count() == 1)
        );
        for index in 0..4 {
            assert_eq!(
                stacked.slot(PlayerSlot::Crafting(index)).unwrap().count(),
                1
            );
        }

        let mut swap = honey_grid(2, 2);
        assert!(swap.set_slot(PlayerSlot::Storage(0), None));
        let drops = swap
            .swap_slot(
                PlayerSlot::CraftResult,
                PlayerSlot::Storage(0),
                false,
                Some(&recipes),
            )
            .unwrap();
        assert_eq!(
            swap.slot(PlayerSlot::Storage(0)).unwrap().id(),
            "minecraft:honey_block"
        );
        assert_eq!(drops.len(), 4);

        let mut quick = honey_grid(2, 2);
        assert!(quick.set_slot(
            PlayerSlot::Storage(8),
            ItemStack::new(
                "minecraft:honey_block".into(),
                63,
                64,
                Tag::Compound(vec![])
            )
        ));
        let drops = quick.quick_crafting_result(&recipes).unwrap();
        assert_eq!(quick.slot(PlayerSlot::Storage(8)).unwrap().count(), 64);
        assert_eq!(drops.len(), 4);
        assert!(
            drops
                .iter()
                .all(|item| item.id() == "minecraft:glass_bottle")
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn crafting_remainders_and_result_slot_match_java() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let run = |command: &mut Command| {
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        for (name, source) in [
            (
                "CraftingRemainderOracle",
                include_str!("../tests/java/CraftingRemainderOracle.java"),
            ),
            (
                "CraftingRemainderSlotOracle",
                include_str!("../tests/java/CraftingRemainderSlotOracle.java"),
            ),
        ] {
            let file = temp.path().join(format!("{name}.java"));
            std::fs::write(&file, source).unwrap();
            run(Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg(&file));
            run(Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg(name)
                .arg(temp.path().join(format!("{name}.json"))));
        }
        let prototypes: serde_json::Value = serde_json::from_slice(
            &std::fs::read(temp.path().join("CraftingRemainderOracle.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(prototypes.as_object().unwrap().len(), 5);
        for (id, expected) in prototypes.as_object().unwrap() {
            let item = crafting_remainder(id).unwrap();
            assert_eq!(item.id(), expected[0].as_str().unwrap(), "{id}");
            assert_eq!(item.count(), expected[1].as_u64().unwrap() as u32, "{id}");
            assert_eq!(
                ordinary_item_default_max(id),
                Some(expected[2].as_u64().unwrap() as u32),
                "{id}"
            );
        }
        let rows: Vec<serde_json::Value> = serde_json::from_slice(
            &std::fs::read(temp.path().join("CraftingRemainderSlotOracle.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(rows.len(), 18);
        let describe = |item: Option<&ItemStack>| {
            item.map_or_else(String::new, |item| {
                format!("{}:{}", item.id(), item.count())
            })
        };
        for row in rows {
            let mut inventory = honey_grid(
                row["count"].as_u64().unwrap() as u32,
                row["storage"].as_u64().unwrap() as u8,
            );
            let drops = inventory
                .take_crafting_result_with_mode(
                    &honey_recipes(),
                    row["creative"].as_bool().unwrap(),
                )
                .unwrap();
            for index in 0..4 {
                assert_eq!(
                    describe(inventory.slot(PlayerSlot::Crafting(index))),
                    row["grid"][index as usize].as_str().unwrap(),
                    "{row}"
                );
            }
            for index in 0..36 {
                assert_eq!(
                    describe(inventory.slot(PlayerSlot::Storage(index))),
                    row["slots"][index as usize].as_str().unwrap(),
                    "{row}"
                );
            }
            let actual: Vec<_> = drops.iter().map(|item| describe(Some(item))).collect();
            let expected: Vec<_> = row["drops"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap())
                .collect();
            assert_eq!(actual, expected, "{row}");
        }
    }

    #[test]
    fn durability_bar_respects_item_component_overrides() {
        let make = |components| {
            ItemStack::unresolved("minecraft:iron_boots".into(), 1, Tag::Compound(components))
                .unwrap()
        };
        let damage = ("minecraft:damage".into(), Tag::Int(2));
        assert!(make(vec![damage.clone()]).durability_bar().is_some());
        assert_eq!(
            make(vec![
                damage.clone(),
                ("minecraft:unbreakable".into(), Tag::Compound(vec![]))
            ])
            .durability_bar(),
            None
        );
        assert_eq!(
            make(vec![
                damage.clone(),
                ("!minecraft:max_damage".into(), Tag::Compound(vec![]))
            ])
            .durability_bar(),
            None
        );
        assert_eq!(
            make(vec![damage, ("minecraft:max_damage".into(), Tag::Int(4))])
                .durability_bar()
                .unwrap()
                .0,
            7
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn durability_bar_components_match_java_item_stacks() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("ItemDurabilityBarOracle.java");
        let output = temp.path().join("bars.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/ItemDurabilityBarOracle.java"),
        )
        .unwrap();
        let run = |command: &mut Command| {
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg(&source));
        run(Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg("ItemDurabilityBarOracle")
            .arg(&output));
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(rows.len(), 216);
        for row in rows {
            let mut components = Vec::new();
            let maximum = row["maximum"].as_i64().unwrap() as i32;
            let kind = row["kind"].as_i64().unwrap();
            if kind == 2 {
                components.push(("!minecraft:max_damage".into(), Tag::Compound(vec![])));
            } else if maximum > 0 {
                components.push(("minecraft:max_damage".into(), Tag::Int(maximum)));
            }
            if kind == 3 {
                components.push(("!minecraft:damage".into(), Tag::Compound(vec![])));
            } else {
                components.push((
                    "minecraft:damage".into(),
                    Tag::Int(row["damage"].as_i64().unwrap() as i32),
                ));
            }
            if kind == 1 {
                components.push(("minecraft:unbreakable".into(), Tag::Compound(vec![])));
            }
            let item = ItemStack::unresolved(
                format!("minecraft:{}", row["name"].as_str().unwrap()),
                1,
                Tag::Compound(components),
            )
            .unwrap();
            let actual = item.durability_bar();
            assert_eq!(actual.is_some(), row["visible"].as_bool().unwrap(), "{row}");
            if let Some((width, rgb)) = actual {
                let color =
                    (u32::from(rgb[0]) << 16) | (u32::from(rgb[1]) << 8) | u32::from(rgb[2]);
                assert_eq!(width, row["width"].as_u64().unwrap() as u32, "{row}");
                assert_eq!(color, row["color"].as_u64().unwrap() as u32, "{row}");
            }
        }
    }

    #[test]
    fn banner_patterns_require_valid_layers_and_empty_matches_the_default() {
        use native_persistence::nbt::TagType;
        let empty = Tag::Compound(vec![(
            "minecraft:banner_patterns".into(),
            Tag::List {
                element_type: TagType::End,
                values: vec![],
            },
        )]);
        let plain = ItemStack::new(
            "minecraft:white_banner".into(),
            1,
            16,
            Tag::Compound(vec![]),
        )
        .unwrap();
        let explicit =
            ItemStack::new("minecraft:white_banner".into(), 1, 16, empty.clone()).unwrap();
        assert_eq!(saved_item_max(plain.id(), &empty), Some(16));
        assert!(plain.same_item_and_components(&explicit));
        let invalid = Tag::Compound(vec![(
            "minecraft:banner_patterns".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: vec![Tag::Compound(vec![
                    ("pattern".into(), Tag::String("minecraft:cross".into())),
                    ("color".into(), Tag::String("not_a_color".into())),
                ])],
            },
        )]);
        assert_eq!(saved_item_max(plain.id(), &invalid), None);
        assert_eq!(ordinary_item_default_max("minecraft:unknown_banner"), None);
    }

    #[test]
    fn balance_tracks_components_and_allows_splitting_and_merging() {
        let stone = |count| {
            ItemStack::new("minecraft:stone".into(), count, 64, Tag::Compound(vec![])).unwrap()
        };
        let named = |count| {
            ItemStack::new(
                "minecraft:stone".into(),
                count,
                64,
                Tag::Compound(vec![(
                    "minecraft:custom_data".into(),
                    Tag::Compound(vec![("marker".into(), Tag::Int(1))]),
                )]),
            )
            .unwrap()
        };
        let before = [stone(10), named(2)];
        let after = [stone(4), stone(6), named(2)];
        assert!(validate_item_balance(&before, &after).is_ok());
        assert!(validate_item_balance(&before, &[stone(12)]).is_err());
        assert!(validate_item_balance(&before, &[stone(11), named(2)]).is_err());
        let unknown =
            ItemStack::unresolved("example:unknown".into(), 3, Tag::Compound(vec![])).unwrap();
        assert!(validate_item_balance([&unknown], [&unknown]).is_ok());
        let changed =
            ItemStack::unresolved("example:unknown".into(), 2, Tag::Compound(vec![])).unwrap();
        assert!(validate_item_balance([&unknown], [&changed]).is_err());
    }

    #[test]
    fn filling_bucket_handles_stacks_overflow_and_creative_duplicates() {
        let bucket =
            |count| ItemStack::new("minecraft:bucket".into(), count, 16, Tag::Compound(vec![]));
        let water = || ItemStack::new("minecraft:water_bucket".into(), 1, 1, Tag::Compound(vec![]));
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(PlayerSlot::Offhand, bucket(2));
        for index in 0..36 {
            inventory.set_slot(PlayerSlot::Storage(index), stack("minecraft:stone", 64));
        }
        let overflow = inventory
            .fill_bucket(PlayerSlot::Offhand, "minecraft:water_bucket", false)
            .unwrap()
            .unwrap();
        assert_eq!(
            (overflow.id(), overflow.count()),
            ("minecraft:water_bucket", 1)
        );
        assert_eq!(inventory.slot(PlayerSlot::Offhand).unwrap().count(), 1);
        inventory.set_slot(PlayerSlot::Storage(10), water());
        assert!(
            inventory
                .fill_bucket(PlayerSlot::Offhand, "minecraft:water_bucket", true)
                .unwrap()
                .is_none()
        );
        assert_eq!(inventory.slot(PlayerSlot::Offhand).unwrap().count(), 1);
        assert_eq!(
            inventory
                .storage
                .iter()
                .flatten()
                .filter(|item| item.id() == "minecraft:water_bucket")
                .count(),
            1
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn filling_bucket_inventory_matches_java() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for entry in metadata["libraries"].as_array().unwrap() {
            if let Some(path) = entry["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("BucketInventoryOracle.java");
        let output = temp.path().join("buckets.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/BucketInventoryOracle.java"),
        )
        .unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg("BucketInventoryOracle")
                .arg(&output),
        ] {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "Java oracle failed: {}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(rows.len(), 128);
        let describe = |item: Option<&ItemStack>| match item {
            None => "-".to_string(),
            Some(item) => format!(
                "{}{}",
                match item.id() {
                    "minecraft:stone" => "s",
                    "minecraft:bucket" => "b",
                    "minecraft:water_bucket" => "w",
                    "minecraft:lava_bucket" => "l",
                    "minecraft:glass_bottle" => "g",
                    "minecraft:potion" => "p",
                    id => panic!("unexpected {id}"),
                },
                item.count()
            ),
        };
        for row in rows {
            let flag = |name: &str| row[name].as_bool().unwrap();
            let mut inventory = PlayerInventory::default();
            if flag("full") {
                for i in 0..36 {
                    inventory.set_slot(PlayerSlot::Storage(i), stack("minecraft:stone", 64));
                }
            }
            let result = if flag("lava") {
                "minecraft:lava_bucket"
            } else {
                "minecraft:water_bucket"
            };
            if flag("existing") {
                let existing = if flag("bottle") {
                    ItemStack::new(
                        "minecraft:potion".into(),
                        1,
                        1,
                        Tag::Compound(vec![(
                            "minecraft:potion_contents".into(),
                            Tag::Compound(vec![(
                                "potion".into(),
                                Tag::String("minecraft:water".into()),
                            )]),
                        )]),
                    )
                } else {
                    ItemStack::new(result.into(), 1, 1, Tag::Compound(vec![]))
                };
                inventory.set_slot(PlayerSlot::Storage(5), existing);
            }
            let hand = if flag("offhand") {
                PlayerSlot::Offhand
            } else {
                PlayerSlot::Storage(0)
            };
            inventory.set_slot(
                hand,
                ItemStack::new(
                    if flag("bottle") {
                        "minecraft:glass_bottle"
                    } else {
                        "minecraft:bucket"
                    }
                    .into(),
                    row["count"].as_u64().unwrap() as u32,
                    if flag("bottle") { 64 } else { 16 },
                    Tag::Compound(vec![]),
                ),
            );
            let dropped = if flag("bottle") {
                inventory.fill_bottle(hand, flag("creative"))
            } else {
                inventory.fill_bucket(hand, result, flag("creative"))
            }
            .unwrap();
            assert_eq!(
                describe(dropped.as_ref()),
                row["drop"].as_str().unwrap(),
                "{row}"
            );
            for i in 0..36 {
                assert_eq!(
                    describe(inventory.slot(PlayerSlot::Storage(i))),
                    row["slots"][i as usize].as_str().unwrap(),
                    "slot {i}: {row}"
                );
            }
            assert_eq!(
                describe(inventory.slot(PlayerSlot::Offhand)),
                row["off"].as_str().unwrap(),
                "{row}"
            );
            inventory.set_slot(
                hand,
                ItemStack::new(result.into(), 1, 1, Tag::Compound(vec![])),
            );
            assert!(inventory.empty_bucket(hand, flag("creative")));
            assert_eq!(
                describe(inventory.slot(hand)),
                row["empty"].as_str().unwrap(),
                "{row}"
            );
        }
    }

    #[test]
    fn location_effect_damage_updates_one_slot_and_stages_rng() {
        let components = Tag::Compound(vec![("minecraft:damage".into(), Tag::Int(194))]);
        let boots = ItemStack::new("minecraft:iron_boots".into(), 1, 1, components).unwrap();
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(PlayerSlot::Armor(3), Some(boots.clone()));
        let mut random = LegacyRandom::new(7);
        let before = random.state();
        assert!(
            !inventory
                .change_equipped_item_damage(PlayerSlot::Armor(3), 1, true, &mut random)
                .unwrap()
        );
        assert_eq!(inventory.slot(PlayerSlot::Armor(3)), Some(&boots));
        assert_eq!(random.state(), before);
        assert!(
            inventory
                .change_equipped_item_damage(PlayerSlot::Armor(3), -2, false, &mut random)
                .unwrap()
        );
        assert_eq!(
            inventory
                .slot(PlayerSlot::Armor(3))
                .unwrap()
                .components()
                .get("minecraft:damage"),
            Some(&Tag::Int(192))
        );
        assert!(
            inventory
                .change_equipped_item_damage(PlayerSlot::Armor(3), 3, false, &mut random)
                .unwrap()
        );
        assert!(inventory.slot(PlayerSlot::Armor(3)).is_none());

        let invalid = ItemStack::new(
            "minecraft:iron_boots".into(),
            1,
            1,
            Tag::Compound(vec![
                ("minecraft:damage".into(), Tag::Int(1)),
                ("minecraft:damage".into(), Tag::Int(2)),
            ]),
        )
        .unwrap();
        inventory.set_slot(PlayerSlot::Armor(3), Some(invalid.clone()));
        let before = random.state();
        assert!(
            inventory
                .change_equipped_item_damage(PlayerSlot::Armor(3), 1, false, &mut random)
                .is_err()
        );
        assert_eq!(inventory.slot(PlayerSlot::Armor(3)), Some(&invalid));
        assert_eq!(random.state(), before);
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn location_effect_item_damage_matches_java() {
        use std::{path::PathBuf, process::Command, sync::Arc};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("LocationItemDamageOracle.java");
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/LocationItemDamageOracle.java"),
        )
        .unwrap();
        let mut inputs = Vec::new();
        for amount in [-5, 0, 1, 3] {
            for damage in [0, 5, 194] {
                for max in [12, 195] {
                    for unbreaking in [0, 1, 3] {
                        for unbreakable in [false, true] {
                            for seed in [0, 1, 4096] {
                                inputs.push(serde_json::json!({"amount":amount,"damage":damage,"max":max,"unbreaking":unbreaking,"unbreakable":unbreakable,"seed":seed}));
                            }
                        }
                    }
                }
            }
        }
        std::fs::write(&input, serde_json::to_vec(&inputs).unwrap()).unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg("LocationItemDamageOracle")
                .arg(&input)
                .arg(&output),
        ] {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let expected: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(inputs.len(), expected.len());
        let mut resources = native_resources::packs::ResourceStack::open(&game).unwrap();
        let registry = Arc::new(OxygenEnchantments::load(&mut resources).unwrap());
        for (input, expected) in inputs.iter().zip(expected) {
            let number = |key: &str| input[key].as_i64().unwrap() as i32;
            let mut components = vec![
                ("minecraft:damage".into(), Tag::Int(number("damage"))),
                ("minecraft:max_damage".into(), Tag::Int(number("max"))),
            ];
            if input["unbreakable"].as_bool().unwrap() {
                components.push(("minecraft:unbreakable".into(), Tag::Compound(vec![])));
            }
            if number("unbreaking") > 0 {
                components.push((
                    "minecraft:enchantments".into(),
                    Tag::Compound(vec![(
                        "minecraft:unbreaking".into(),
                        Tag::Int(number("unbreaking")),
                    )]),
                ));
            }
            let mut inventory = PlayerInventory::default();
            inventory.set_enchantments(Arc::clone(&registry));
            inventory.set_slot(
                PlayerSlot::Armor(3),
                ItemStack::new(
                    "minecraft:iron_boots".into(),
                    1,
                    1,
                    Tag::Compound(components),
                ),
            );
            let mut random = LegacyRandom::new(input["seed"].as_i64().unwrap());
            inventory
                .change_equipped_item_damage(
                    PlayerSlot::Armor(3),
                    number("amount"),
                    false,
                    &mut random,
                )
                .unwrap();
            let actual = inventory.slot(PlayerSlot::Armor(3));
            assert_eq!(
                actual.is_none(),
                expected["empty"].as_bool().unwrap(),
                "{input}"
            );
            let damage = actual.map_or(-1, |item| {
                item.components()
                    .get("minecraft:damage")
                    .unwrap()
                    .as_java_int()
                    .unwrap()
                    .clamp(0, number("max"))
            });
            assert_eq!(
                damage,
                expected["damage"].as_i64().unwrap() as i32,
                "{input}"
            );
            assert_eq!(
                random.next_int(),
                expected["next"].as_i64().unwrap() as i32,
                "{input}"
            );
            assert_eq!(
                actual.is_none(),
                expected["broken"].as_bool().unwrap(),
                "{input}"
            );
        }
    }

    #[test]
    fn equipment_wear_is_transactional_and_preserves_unbreakable_items() {
        let item = |id: &str, components| ItemStack::new(id.into(), 1, 1, components).unwrap();
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(
            PlayerSlot::Armor(0),
            Some(item("minecraft:iron_helmet", Tag::Compound(vec![]))),
        );
        inventory.set_slot(
            PlayerSlot::Armor(3),
            Some(item(
                "minecraft:iron_boots",
                Tag::Compound(vec![(
                    "minecraft:unbreakable".into(),
                    Tag::Compound(vec![]),
                )]),
            )),
        );
        inventory.set_slot(
            PlayerSlot::Armor(1),
            Some(item("minecraft:elytra", Tag::Compound(vec![]))),
        );
        inventory
            .damage_equipped_armor(8.0, "minecraft:lava", &mut LegacyRandom::new(0), None, None)
            .unwrap();
        assert_eq!(
            inventory
                .slot(PlayerSlot::Armor(0))
                .unwrap()
                .components()
                .get("minecraft:damage"),
            Some(&Tag::Int(2))
        );
        assert_eq!(
            inventory
                .slot(PlayerSlot::Armor(3))
                .unwrap()
                .components()
                .get("minecraft:damage"),
            None
        );
        assert_eq!(
            inventory
                .slot(PlayerSlot::Armor(1))
                .unwrap()
                .components()
                .get("minecraft:damage"),
            None
        );
        inventory.set_slot(
            PlayerSlot::Armor(3),
            Some(item(
                "minecraft:iron_boots",
                Tag::Compound(vec![(
                    "minecraft:damage_resistant".into(),
                    Tag::Compound(vec![]),
                )]),
            )),
        );
        let before = inventory.clone();
        let mut random = LegacyRandom::new(17);
        let mut expected = random.clone();
        assert!(
            inventory
                .damage_equipped_armor(8.0, "minecraft:lava", &mut random, None, None)
                .is_err()
        );
        assert_eq!(inventory, before);
        assert_eq!(random.next_int(), expected.next_int());
    }

    #[test]
    fn armor_damage_resistance_uses_active_replaced_tags_and_component_patches() {
        struct Data;
        impl native_resources::packs::ResourceProvider for Data {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, folder: &str) -> anyhow::Result<Vec<ResourceId>> {
                let names: &[&str] = match folder {
                    "damage_type" => &["minecraft:lava", "minecraft:generic"],
                    "tags/damage_type" => &["minecraft:is_fire", "example:guard"],
                    _ => &[],
                };
                names.iter().map(|name| ResourceId::parse(name)).collect()
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(path
                    .contains("/damage_type/")
                    .then(|| br#"{"exhaustion":0}"#.to_vec()))
            }
            fn read_data_stack(&mut self, path: &str) -> anyhow::Result<Vec<Vec<u8>>> {
                Ok(match path {
                    "data/example/tags/damage_type/guard.json" => vec![
                        br#"{"values":["minecraft:generic"]}"#.to_vec(),
                        br#"{"replace":true,"values":["minecraft:lava"]}"#.to_vec(),
                    ],
                    "data/minecraft/tags/damage_type/is_fire.json" => {
                        vec![br#"{"values":["minecraft:lava"]}"#.to_vec()]
                    }
                    _ => vec![],
                })
            }
        }
        let tags = OxygenEnchantments::load(&mut Data).unwrap();
        for (id, component, source, expected) in [
            (
                "minecraft:iron_helmet",
                (
                    "minecraft:damage_resistant",
                    Tag::Compound(vec![("types".into(), Tag::String("#example:guard".into()))]),
                ),
                "minecraft:lava",
                0,
            ),
            (
                "minecraft:iron_helmet",
                (
                    "minecraft:damage_resistant",
                    Tag::Compound(vec![("types".into(), Tag::String("#example:guard".into()))]),
                ),
                "minecraft:generic",
                1,
            ),
            (
                "minecraft:netherite_helmet",
                ("!minecraft:damage_resistant", Tag::Compound(vec![])),
                "minecraft:lava",
                1,
            ),
        ] {
            let components = Tag::Compound(vec![(component.0.into(), component.1)]);
            assert_eq!(
                crate::equippable::saved_inventory_max(id, &components),
                Some(1)
            );
            let mut inventory = PlayerInventory::default();
            inventory.set_slot(
                PlayerSlot::Armor(0),
                ItemStack::new(id.into(), 1, 1, components),
            );
            inventory
                .damage_equipped_armor(4.0, source, &mut LegacyRandom::new(0), Some(&tags), None)
                .unwrap();
            assert_eq!(
                inventory
                    .slot(PlayerSlot::Armor(0))
                    .unwrap()
                    .components()
                    .get("minecraft:damage")
                    .and_then(Tag::as_java_int)
                    .unwrap_or(0),
                expected
            );
        }
    }

    #[test]
    fn break_sound_components_are_validated_without_losing_other_data() {
        let components = |key: &str, value| Tag::Compound(vec![(key.into(), value)]);
        for (value, expected) in [
            (
                Tag::String("block.anvil.break".into()),
                Some("minecraft:block.anvil.break"),
            ),
            (
                Tag::Compound(vec![
                    ("sound_id".into(), Tag::String("example:impact".into())),
                    ("range".into(), Tag::Float(8.0)),
                ]),
                Some("example:impact"),
            ),
            (Tag::String("Invalid Sound".into()), None),
            (
                Tag::Compound(vec![
                    ("sound_id".into(), Tag::String("example:a".into())),
                    ("sound_id".into(), Tag::String("example:b".into())),
                ]),
                None,
            ),
        ] {
            let component = components("minecraft:break_sound", value.clone());
            assert_eq!(
                crate::consume_particles::break_sound_id(&value).as_deref(),
                expected
            );
            assert_eq!(
                saved_item_max("minecraft:stone_pickaxe", &component),
                expected.map(|_| 1)
            );
            assert_eq!(
                crate::equippable::saved_inventory_max("minecraft:iron_helmet", &component),
                expected.map(|_| 1)
            );
        }
        let conflicting = Tag::Compound(vec![
            (
                "minecraft:break_sound".into(),
                Tag::String("minecraft:entity.item.break".into()),
            ),
            ("!minecraft:break_sound".into(), Tag::Compound(vec![])),
        ]);
        assert_eq!(
            saved_item_max("minecraft:stone_pickaxe", &conflicting),
            None
        );
        assert_eq!(
            crate::equippable::saved_inventory_max("minecraft:iron_helmet", &conflicting),
            None
        );
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn armor_wear_matches_java_player() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("PlayerArmorWearOracle.java");
        let output = temp.path().join("wear.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/PlayerArmorWearOracle.java"),
        )
        .unwrap();
        let compile = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let result = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("PlayerArmorWearOracle")
            .arg(&output)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(rows.len(), 27);
        for row in rows {
            let mut inventory = PlayerInventory::default();
            for (i, (id, maximum)) in [
                ("minecraft:iron_helmet", 165),
                ("minecraft:iron_chestplate", 240),
                ("minecraft:iron_leggings", 225),
                ("minecraft:iron_boots", 195),
            ]
            .into_iter()
            .enumerate()
            {
                let initial = (row["initial"].as_i64().unwrap() as i32).min(maximum - 1);
                inventory.set_slot(
                    PlayerSlot::Armor(i as u8),
                    ItemStack::new(
                        id.into(),
                        1,
                        1,
                        Tag::Compound(vec![("minecraft:damage".into(), Tag::Int(initial))]),
                    ),
                );
            }
            let mut armor = crate::equipment_attributes::ArmorTracker::default();
            armor.refresh(&inventory).unwrap();
            let mut vitals = crate::survival::PlayerVitals {
                health: 100.0,
                max_health: 100.0,
                ..Default::default()
            };
            crate::fall::FallTracker::default()
                .damage_with_equipment(
                    row["amount"].as_f64().unwrap() as f32,
                    "minecraft:lava",
                    &mut inventory,
                    &mut armor,
                    &mut vitals,
                    crate::GameMode::Survival,
                    crate::survival::SurvivalRules::default(),
                    &mut crate::fall::DamageCooldown::default(),
                    &mut LegacyRandom::new(0),
                    None,
                )
                .unwrap();
            assert_eq!(
                vitals.health.to_bits(),
                row["health_bits"].as_i64().unwrap() as u32,
                "{row}"
            );
            for i in 0..4 {
                let actual = inventory
                    .slot(PlayerSlot::Armor(i))
                    .map(|item| {
                        item.components()
                            .get("minecraft:damage")
                            .and_then(Tag::as_java_int)
                            .unwrap_or(0)
                    })
                    .unwrap_or(-1);
                assert_eq!(
                    i64::from(actual),
                    row["damage"][i as usize].as_i64().unwrap(),
                    "{row}, slot {i}"
                );
            }
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn armor_damage_resistance_matches_java_player() {
        use native_persistence::nbt::TagType;
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("EquipmentResistanceOracle.java");
        let output = temp.path().join("resistance.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/EquipmentResistanceOracle.java"),
        )
        .unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg("EquipmentResistanceOracle")
                .arg(&output),
        ] {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(rows.len(), 96);
        let mut source = native_resources::packs::ResourceStack::open(&game).unwrap();
        let items = source.vanilla_item_registry().unwrap();
        let tags = Arc::new(OxygenEnchantments::load(&mut source).unwrap());
        for row in rows {
            let variant = row["variant"].as_u64().unwrap();
            let (id, maximum) = if variant >= 4 {
                ("minecraft:netherite_helmet", 407)
            } else {
                ("minecraft:iron_helmet", 165)
            };
            let mut components = vec![(
                "minecraft:damage".into(),
                Tag::Int((row["initial"].as_i64().unwrap() as i32).min(maximum - 1)),
            )];
            if variant == 5 {
                components.push(("!minecraft:damage_resistant".into(), Tag::Compound(vec![])));
            }
            if [1, 2, 3, 6, 7].contains(&variant) {
                let types = if variant == 7 {
                    Tag::String("#minecraft:is_fire".into())
                } else {
                    Tag::List {
                        element_type: TagType::String,
                        values: match variant {
                            1 => vec![Tag::String("minecraft:lava".into())],
                            2 | 6 => vec![Tag::String("minecraft:cactus".into())],
                            _ => vec![],
                        },
                    }
                };
                components.push((
                    "minecraft:damage_resistant".into(),
                    Tag::Compound(vec![("types".into(), types)]),
                ));
            }
            let components = Tag::Compound(components);
            assert_eq!(
                crate::equippable::saved_inventory_max(id, &components),
                Some(1),
                "{row}"
            );
            let mut inventory = PlayerInventory::default();
            inventory.set_slot(
                PlayerSlot::Armor(0),
                ItemStack::new(id.into(), 1, 1, components),
            );
            let mut armor = crate::equipment_attributes::ArmorTracker::default();
            armor.set_enchantments(Arc::clone(&tags));
            armor.refresh(&inventory).unwrap();
            let mut fall = crate::fall::FallTracker::default();
            fall.configure(
                crate::player_data::SavedAttribute::with_base(3.0),
                crate::player_data::SavedAttribute::with_base(1.0),
                Default::default(),
                Arc::clone(&tags),
            );
            let mut vitals = crate::survival::PlayerVitals {
                health: 100.0,
                max_health: 100.0,
                ..Default::default()
            };
            fall.damage_with_equipment(
                row["amount"].as_f64().unwrap() as f32,
                if row["lava"].as_bool().unwrap() {
                    "minecraft:lava"
                } else {
                    "minecraft:cactus"
                },
                &mut inventory,
                &mut armor,
                &mut vitals,
                crate::GameMode::Survival,
                crate::survival::SurvivalRules::default(),
                &mut crate::fall::DamageCooldown::default(),
                &mut LegacyRandom::new(0),
                Some(&items),
            )
            .unwrap();
            let damage = inventory
                .slot(PlayerSlot::Armor(0))
                .map(|item| {
                    item.components()
                        .get("minecraft:damage")
                        .and_then(Tag::as_java_int)
                        .unwrap_or(0)
                })
                .unwrap_or(-1);
            assert_eq!(i64::from(damage), row["damage"].as_i64().unwrap(), "{row}");
            assert_eq!(
                vitals.health.to_bits(),
                row["health_bits"].as_i64().unwrap() as u32,
                "{row}"
            );
        }
    }

    #[test]
    fn efficiency_tool_retains_enchantment_when_damaged() {
        struct Data;
        impl native_resources::packs::ResourceProvider for Data {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, path: &str) -> anyhow::Result<Vec<ResourceId>> {
                Ok(if path == "enchantment" {
                    vec![ResourceId::parse("minecraft:efficiency")?]
                } else {
                    vec![]
                })
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(path
                    .ends_with("/enchantment/efficiency.json")
                    .then(|| br#"{"slots":["mainhand"],"effects":{}}"#.to_vec()))
            }
        }
        let components = Tag::Compound(vec![(
            "minecraft:enchantments".into(),
            Tag::Compound(vec![("minecraft:efficiency".into(), Tag::Int(5))]),
        )]);
        assert_eq!(
            saved_item_max("minecraft:iron_pickaxe", &components),
            Some(1)
        );
        let tool =
            ItemStack::new("minecraft:iron_pickaxe".into(), 1, 1, components.clone()).unwrap();
        let mut inventory = PlayerInventory::default();
        inventory.set_enchantments(Arc::new(OxygenEnchantments::load(&mut Data).unwrap()));
        inventory.set_slot(PlayerSlot::Storage(0), Some(tool));
        assert!(inventory.damage_selected_tool(1, &mut LegacyRandom::new(0)));
        let after = inventory.slot(PlayerSlot::Storage(0)).unwrap();
        assert_eq!(
            after.components().get("minecraft:enchantments"),
            components.get("minecraft:enchantments")
        );
        assert_eq!(
            after.components().get("minecraft:damage"),
            Some(&Tag::Int(1))
        );
        let unbreaking = Tag::Compound(vec![(
            "minecraft:enchantments".into(),
            Tag::Compound(vec![("minecraft:unbreaking".into(), Tag::Int(1))]),
        )]);
        assert_eq!(
            saved_item_max("minecraft:iron_pickaxe", &unbreaking),
            Some(1)
        );
    }

    #[test]
    fn tool_damage_uses_active_pack_effects_and_world_random() {
        struct Data(f32);
        impl native_resources::packs::ResourceProvider for Data {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, path: &str) -> anyhow::Result<Vec<ResourceId>> {
                Ok(if path == "enchantment" {
                    vec![
                        ResourceId::parse("minecraft:efficiency")?,
                        ResourceId::parse("minecraft:unbreaking")?,
                    ]
                } else {
                    vec![]
                })
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(if path.ends_with("/enchantment/efficiency.json") {
                    Some(br#"{"slots":["mainhand"],"effects":{}}"#.to_vec())
                } else if path.ends_with("/enchantment/unbreaking.json") {
                    Some(format!(r#"{{"slots":["any"],"effects":{{"minecraft:item_damage":[{{"effect":{{"type":"minecraft:remove_binomial","chance":{}}}}}]}}}}"#, self.0).into_bytes())
                } else {
                    None
                })
            }
        }
        for chance in [0.0, 1.0] {
            let components = Tag::Compound(vec![(
                "minecraft:enchantments".into(),
                Tag::Compound(vec![
                    ("minecraft:efficiency".into(), Tag::Int(5)),
                    ("minecraft:unbreaking".into(), Tag::Int(3)),
                ]),
            )]);
            assert_eq!(
                saved_item_max("minecraft:iron_pickaxe", &components),
                Some(1)
            );
            let tool =
                ItemStack::new("minecraft:iron_pickaxe".into(), 1, 1, components.clone()).unwrap();
            let mut inventory = PlayerInventory::default();
            inventory.set_enchantments(Arc::new(
                OxygenEnchantments::load(&mut Data(chance)).unwrap(),
            ));
            inventory.set_slot(PlayerSlot::Storage(0), Some(tool));
            let mut random = LegacyRandom::new(123);
            let mut expected = random.clone();
            expected.next_float();
            assert_eq!(
                inventory.damage_selected_tool(1, &mut random),
                chance == 0.0
            );
            assert_eq!(random.next_int(), expected.next_int());
            let item = inventory.slot(PlayerSlot::Storage(0)).unwrap();
            assert_eq!(
                item.components().get("minecraft:enchantments"),
                components.get("minecraft:enchantments")
            );
            assert_eq!(
                item.components().get("minecraft:damage"),
                if chance == 0.0 {
                    Some(&Tag::Int(1))
                } else {
                    None
                }
            );
        }
        let registry = Arc::new(OxygenEnchantments::load(&mut Data(0.5)).unwrap());
        for seed in 0..32 {
            let enchanted = Tag::Compound(vec![(
                "minecraft:enchantments".into(),
                Tag::Compound(vec![("minecraft:unbreaking".into(), Tag::Int(3))]),
            )]);
            let mut inventory = PlayerInventory::default();
            inventory.set_enchantments(Arc::clone(&registry));
            for (slot, id) in [
                (PlayerSlot::Armor(0), "minecraft:iron_helmet"),
                (PlayerSlot::Armor(3), "minecraft:iron_boots"),
            ] {
                inventory.set_slot(slot, ItemStack::new(id.into(), 1, 1, enchanted.clone()));
            }
            let mut random = LegacyRandom::new(seed);
            let mut expected_random = random.clone();
            let id = ResourceId::parse("minecraft:unbreaking").unwrap();
            let expected: Vec<i32> = ["minecraft:iron_boots", "minecraft:iron_helmet"]
                .into_iter()
                .map(|item| {
                    registry
                        .apply_item_damage(&id, 3, item, 2.0, &mut || expected_random.next_float())
                        .unwrap()
                        .0 as i32
                })
                .collect();
            inventory
                .damage_equipped_armor(8.0, "minecraft:lava", &mut random, Some(&registry), None)
                .unwrap();
            for (slot, damage) in [PlayerSlot::Armor(3), PlayerSlot::Armor(0)]
                .into_iter()
                .zip(expected)
            {
                assert_eq!(
                    inventory
                        .slot(slot)
                        .unwrap()
                        .components()
                        .get("minecraft:damage")
                        .and_then(Tag::as_java_int)
                        .unwrap_or(0),
                    damage
                );
            }
            assert_eq!(random.next_int(), expected_random.next_int());
        }
    }

    #[test]
    fn pick_item_preserves_enchanted_slots_and_unresolved_items() {
        let stack = |id: &str, components| ItemStack::new(id.into(), 1, 64, components).unwrap();
        let plain = || Tag::Compound(vec![]);
        let enchanted = || {
            Tag::Compound(vec![(
                "minecraft:enchantments".into(),
                Tag::Compound(vec![("minecraft:unbreaking".into(), Tag::Int(1))]),
            )])
        };
        let mut inventory = PlayerInventory::default();
        for i in 0..9 {
            inventory.set_slot(
                PlayerSlot::Storage(i),
                Some(stack("minecraft:dirt", enchanted())),
            );
        }
        inventory.set_slot(
            PlayerSlot::Storage(5),
            Some(stack("minecraft:dirt", plain())),
        );
        inventory.select(3);
        assert!(inventory.pick_item(stack("minecraft:stone", plain()), true));
        assert_eq!(inventory.selected(), 5);
        assert_eq!(
            inventory.slot(PlayerSlot::Storage(9)).unwrap().id(),
            "minecraft:dirt"
        );
        assert_eq!(
            inventory.slot(PlayerSlot::Storage(5)).unwrap().id(),
            "minecraft:stone"
        );

        inventory.set_slot(
            PlayerSlot::Storage(0),
            ItemStack::unresolved("minecraft:stone".into(), 1, plain()),
        );
        let before = inventory.clone();
        assert!(!inventory.pick_item(stack("minecraft:stone", plain()), true));
        assert_eq!(inventory, before);
    }

    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn death_inventory_and_container_return_match_java() {
        use serde_json::{Value, json};
        use std::{ffi::OsString, path::PathBuf, process::Command};
        const IDS: [&str; 9] = [
            "",
            "minecraft:stone",
            "minecraft:dirt",
            "minecraft:apple",
            "minecraft:oak_planks",
            "minecraft:cobblestone",
            "minecraft:grass_block",
            "minecraft:iron_ingot",
            "minecraft:gold_ingot",
        ];
        fn next(seed: &mut u64) -> u32 {
            *seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (*seed >> 32) as u32
        }
        fn generate(seed: &mut u64, filled: u32, full_stack: bool, allow_curse: bool) -> Value {
            if next(seed) % 100 >= filled {
                return json!([0, 0, 0]);
            }
            let id = next(seed) % 8 + 1;
            let count = if full_stack { 64 } else { next(seed) % 64 + 1 };
            let cursed = allow_curse && next(seed).is_multiple_of(4);
            json!([id, count, u8::from(cursed)])
        }
        fn stack_from(value: &Value) -> Option<ItemStack> {
            let id = value[0].as_u64().unwrap() as usize;
            if id == 0 {
                return None;
            }
            let components = if value[2].as_u64() == Some(1) {
                Tag::Compound(vec![(
                    "minecraft:enchantments".into(),
                    Tag::Compound(vec![("minecraft:vanishing_curse".into(), Tag::Int(1))]),
                )])
            } else {
                Tag::Compound(vec![])
            };
            ItemStack::new(
                IDS[id].into(),
                value[1].as_u64().unwrap() as u32,
                64,
                components,
            )
        }
        fn describe(item: Option<&ItemStack>) -> Value {
            item.map_or(json!([0, 0, 0]), |item| {
                let id = IDS.iter().position(|id| *id == item.id()).unwrap();
                let cursed = item
                    .components()
                    .get("minecraft:enchantments")
                    .and_then(|value| value.get("minecraft:vanishing_curse"))
                    .is_some();
                json!([id, item.count(), u8::from(cursed)])
            })
        }
        let mut seed = 7_u64;
        let mut cases = Vec::new();
        for index in 0..256 {
            let density = [0, 50, 95, 100][index % 4];
            let full = index % 8 == 3;
            let slots: Vec<_> = (0..36)
                .map(|_| generate(&mut seed, density, full, true))
                .collect();
            let armor: Vec<_> = (0..4)
                .map(|_| generate(&mut seed, 65, false, true))
                .collect();
            let craft: Vec<_> = (0..4)
                .map(|_| generate(&mut seed, 70, false, false))
                .collect();
            let cursor = generate(&mut seed, 75, false, false);
            let offhand = generate(&mut seed, 70, false, true);
            cases.push(
                json!({"keep":(index / 4) % 2 == 0, "selected":next(&mut seed)%9,
                "slots":slots,"armor":armor,"craft":craft,"cursor":cursor,"offhand":offhand}),
            );
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft")
            });
        let mut resources = native_resources::packs::ResourceStack::open(&game).unwrap();
        let enchantments = Arc::new(OxygenEnchantments::load(&mut resources).unwrap());
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath: OsString = std::env::join_paths(paths).unwrap();
        let java_bin = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("DeathInventoryOracle.java");
        let input = temp.path().join("cases.json");
        let output = temp.path().join("results.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/DeathInventoryOracle.java"),
        )
        .unwrap();
        std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
        let compiled = Command::new(java_bin.join("javac"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let run = Command::new(java_bin.join("java"))
            .arg("-cp")
            .arg(&classpath)
            .arg("DeathInventoryOracle")
            .arg(&input)
            .arg(&output)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        let results: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(cases.len(), results.len());
        for (case, expected) in cases.iter().zip(results) {
            let mut inventory = PlayerInventory {
                menu: Some(InventoryMenu::Player),
                selected: case["selected"].as_u64().unwrap() as u8,
                cursor: stack_from(&case["cursor"]),
                offhand: stack_from(&case["offhand"]),
                enchantments: Some(Arc::clone(&enchantments)),
                ..Default::default()
            };
            for i in 0..36 {
                inventory.storage[i] = stack_from(&case["slots"][i]);
            }
            for i in 0..4 {
                inventory.armor[i] = stack_from(&case["armor"][i]);
                inventory.crafting[i] = stack_from(&case["craft"][i]);
            }
            let drops = inventory
                .take_death_drops(case["keep"].as_bool().unwrap())
                .unwrap();
            let actual = json!({
                "loot":drops.inventory.iter().map(|item| describe(Some(item))).collect::<Vec<_>>(),
                "overflow":drops.container_overflow.iter().map(|item| describe(Some(item))).collect::<Vec<_>>(),
                "slots":inventory.storage.iter().map(|item| describe(item.as_ref())).collect::<Vec<_>>(),
                "armor":inventory.armor.iter().map(|item| describe(item.as_ref())).collect::<Vec<_>>(),
                "offhand":describe(inventory.offhand.as_ref()),
            });
            assert_eq!(actual, expected, "case {case}");
        }
    }

    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn experience_repair_matches_vanilla_orb_and_player_random() {
        use native_resources::packs::ResourceStack;
        use serde_json::{Value, json};
        use std::{ffi::OsString, path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = ResourceStack::open(&game).unwrap();
        let enchantments = Arc::new(OxygenEnchantments::load(&mut resources).unwrap());
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath: OsString = std::env::join_paths(paths).unwrap();
        let source = temp.path().join("ExperienceRepairOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/ExperienceRepairOracle.java"),
        )
        .unwrap();
        let run = |command: &mut Command| {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "repair oracle failed:\n{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source));
        let slots = [
            PlayerSlot::Storage(0),
            PlayerSlot::Offhand,
            PlayerSlot::Armor(3),
            PlayerSlot::Armor(2),
            PlayerSlot::Armor(1),
            PlayerSlot::Armor(0),
        ];
        let types = [
            "minecraft:diamond_pickaxe",
            "minecraft:diamond_sword",
            "minecraft:diamond_boots",
            "minecraft:diamond_leggings",
            "minecraft:diamond_chestplate",
            "minecraft:diamond_helmet",
        ];
        let mut cases = Vec::new();
        let mut outputs = Vec::new();
        for index in 0..256 {
            let amount = [1, 3, 7, 17, 37, 73, 149, 2477][index % 8];
            let seed = index as i64 * 71 + 13;
            let mut generator = LegacyRandom::new(index as i64 * 193 + 29);
            let mut inventory = PlayerInventory::default();
            inventory.set_enchantments(Arc::clone(&enchantments));
            let mut damages = Vec::new();
            let mut flags = Vec::new();
            for i in 0..6 {
                let damage =
                    [0, 1, 2, 3, 5, 17, 48, 201][generator.next_int_bound(8).unwrap() as usize];
                let mending = generator.next_bool();
                let mut components = vec![("minecraft:damage".into(), Tag::Int(damage))];
                if mending {
                    components.push((
                        "minecraft:enchantments".into(),
                        Tag::Compound(vec![("minecraft:mending".into(), Tag::Int(1))]),
                    ));
                }
                inventory.set_slot(
                    slots[i],
                    ItemStack::new(types[i].into(), 1, 1, Tag::Compound(components)),
                );
                damages.push(damage);
                flags.push(mending);
            }
            let mut rng = LegacyRandom::new(seed);
            let (remaining, after) = inventory.repair_with_experience(amount, &mut rng).unwrap();
            let after = after.as_ref().unwrap_or(&inventory);
            let result_damage: Vec<_> = slots
                .iter()
                .map(|slot| {
                    after
                        .slot(*slot)
                        .unwrap()
                        .components()
                        .get("minecraft:damage")
                        .unwrap()
                        .as_java_int()
                        .unwrap()
                })
                .collect();
            cases.push(json!({"seed":seed,"xp":amount,"damage":damages,"mending":flags}));
            outputs.push(
                json!({"remaining":remaining,"damage":result_damage,"next_random":rng.next_int()}),
            );
        }
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        let saved = temp.path().join("saved-item.nbt");
        let effect_input = temp.path().join("effect-input.json");
        let effect_output = temp.path().join("effect-output.json");
        let effect_key_output = temp.path().join("effect-key-output.json");
        struct EffectSource(Value);
        impl native_resources::packs::ResourceProvider for EffectSource {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, folder: &str) -> anyhow::Result<Vec<ResourceId>> {
                if folder == "enchantment" {
                    Ok(vec![ResourceId::parse("example:repair")?])
                } else {
                    Ok(Vec::new())
                }
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                if path == "data/example/enchantment/repair.json" {
                    Ok(Some(serde_json::to_vec(
                        &json!({"slots":["any"],"effects":{"minecraft:repair_with_xp":[{"effect":self.0}]}}),
                    )?))
                } else {
                    Ok(None)
                }
            }
        }
        let effects = [
            json!({"type":"minecraft:add","value":{"type":"minecraft:linear","base":1.25,"per_level_above_first":0.5}}),
            json!({"type":"minecraft:multiply","factor":2.0}),
            json!({"type":"minecraft:set","value":3.75}),
            json!({"type":"minecraft:exponential","base":2.0,"exponent":3.0}),
            json!({"type":"minecraft:all_of","effects":[{"type":"minecraft:add","value":0.5},{"type":"minecraft:multiply","factor":1.5}]}),
            json!({"type":":multiply","factor":2.0}),
            json!({"type":":add","value":{"type":":linear","base":1.25,"per_level_above_first":0.5}}),
        ];
        let mut effect_cases = Vec::new();
        let mut effect_expected = Vec::new();
        for effect in effects {
            let registry = OxygenEnchantments::load(&mut EffectSource(effect.clone())).unwrap();
            for level in [1, 2, 5, 10] {
                for value in [0.0_f32, 1.0, 7.0, 17.5, 2477.0] {
                    effect_cases.push(json!({"effect":effect,"level":level,"value":value}));
                    effect_expected.push(
                        registry
                            .apply_repair_with_xp(
                                &ResourceId::parse("example:repair").unwrap(),
                                level,
                                value,
                            )
                            .unwrap()
                            .expect("test effect is present")
                            .to_bits() as i32,
                    );
                }
            }
        }
        std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
        std::fs::write(&effect_input, serde_json::to_vec(&effect_cases).unwrap()).unwrap();
        run(Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("ExperienceRepairOracle")
            .arg(&input)
            .arg(&output)
            .arg(&saved)
            .arg(&effect_input)
            .arg(&effect_output)
            .arg(&effect_key_output));
        let results: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(results.len(), cases.len());
        for (index, (actual, expected)) in outputs.iter().zip(results.iter()).enumerate() {
            assert_eq!(actual, expected, "case {index}: {}", cases[index]);
        }
        let effect_results: Vec<i32> =
            serde_json::from_slice(&std::fs::read(effect_output).unwrap()).unwrap();
        assert_eq!(effect_results, effect_expected);
        let key_results: Vec<bool> =
            serde_json::from_slice(&std::fs::read(effect_key_output).unwrap()).unwrap();
        assert_eq!(key_results, [true, true, true, false, false, false]);
        let mut item = native_persistence::nbt::read(&std::fs::read(saved).unwrap())
            .unwrap()
            .value;
        let Tag::Compound(fields) = &mut item else {
            panic!("Java saved item is not a compound")
        };
        fields.push(("Slot".into(), Tag::Byte(0)));
        let player = native_persistence::nbt::NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Inventory".into(),
                Tag::List {
                    element_type: native_persistence::nbt::TagType::Compound,
                    values: vec![item],
                },
            )]),
        };
        let mut inventory = crate::player_data::read_saved_player(&player).unwrap();
        assert_eq!(
            inventory.slot(PlayerSlot::Storage(0)).unwrap().max_count(),
            Some(1)
        );
        inventory.set_enchantments(enchantments);
        let (remaining, repaired) = inventory
            .repair_with_experience(7, &mut LegacyRandom::new(9))
            .unwrap();
        assert_eq!(remaining, 0);
        assert_eq!(
            repaired
                .unwrap()
                .slot(PlayerSlot::Storage(0))
                .unwrap()
                .components()
                .get("minecraft:damage"),
            Some(&Tag::Int(7))
        );
    }

    #[test]
    fn experience_pickup_resolves_repair_effect_and_equipment_slot_from_data_pack() {
        use native_resources::packs::ResourceProvider;
        struct Source {
            repair: bool,
            group: &'static str,
            abbreviation: u8,
        }
        impl ResourceProvider for Source {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, _: &str) -> anyhow::Result<Vec<ResourceId>> {
                Ok(vec![ResourceId::parse("example:enchantment")?])
            }
            fn read_data(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                let effects = if self.repair && self.abbreviation == 2 {
                    serde_json::json!({":repair_with_xp":[{"effect":{"type":":multiply","factor":2}}]})
                } else if self.repair && self.abbreviation == 1 {
                    serde_json::json!({"repair_with_xp":[{"effect":{"type":"multiply","factor":2}}]})
                } else if self.repair {
                    serde_json::json!({"minecraft:repair_with_xp":[{"effect":{"type":"minecraft:multiply","factor":2}}]})
                } else {
                    serde_json::json!({})
                };
                Ok(Some(serde_json::to_vec(
                    &serde_json::json!({"slots":[self.group],"effects":effects}),
                )?))
            }
        }
        for (repair, group, abbreviation, remaining) in [
            (false, "hand", 0, 7),
            (true, "armor", 0, 7),
            (true, "hand", 0, 3),
            (true, "hand", 1, 3),
            (true, "hand", 2, 3),
        ] {
            let stack = ItemStack::new(
                "minecraft:diamond_pickaxe".into(),
                1,
                1,
                Tag::Compound(vec![
                    ("minecraft:damage".into(), Tag::Int(8)),
                    (
                        "minecraft:enchantments".into(),
                        Tag::Compound(vec![("example:enchantment".into(), Tag::Int(1))]),
                    ),
                ]),
            )
            .unwrap();
            let mut inventory = PlayerInventory::default();
            inventory.set_slot(PlayerSlot::Storage(0), Some(stack));
            assert!(
                inventory
                    .repair_with_experience(7, &mut LegacyRandom::new(1))
                    .is_err()
            );
            inventory.set_enchantments(Arc::new(
                OxygenEnchantments::load(&mut Source {
                    repair,
                    group,
                    abbreviation,
                })
                .unwrap(),
            ));
            let (result, repaired) = inventory
                .repair_with_experience(7, &mut LegacyRandom::new(1))
                .unwrap();
            assert_eq!(result, remaining);
            if repair && group == "hand" {
                let repaired = repaired.unwrap();
                assert_eq!(
                    repaired
                        .slot(PlayerSlot::Storage(0))
                        .unwrap()
                        .components()
                        .get("minecraft:damage"),
                    Some(&Tag::Int(0))
                );
            } else {
                assert!(repaired.is_none());
            }
        }
    }

    #[test]
    fn multiple_repair_enchantments_are_withheld_until_their_order_is_known() {
        use native_resources::packs::ResourceProvider;
        struct Source;
        impl ResourceProvider for Source {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, folder: &str) -> anyhow::Result<Vec<ResourceId>> {
                if folder == "enchantment" {
                    ["example:first", "example:second", "example:other"]
                        .into_iter()
                        .map(ResourceId::parse)
                        .collect()
                } else {
                    Ok(Vec::new())
                }
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                let data = match path {
                    "data/example/enchantment/first.json" => br#"{"slots":["any"],"effects":{"minecraft:repair_with_xp":[{"effect":{"type":"minecraft:multiply","factor":2}}]}}"#.as_slice(),
                    "data/example/enchantment/second.json" => br#"{"slots":["any"],"effects":{"minecraft:repair_with_xp":[{"effect":{"type":"minecraft:add","value":3}}]}}"#.as_slice(),
                    "data/example/enchantment/other.json" => br#"{"slots":["any"],"effects":{}}"#.as_slice(),
                    _ => return Ok(None),
                };
                Ok(Some(data.to_vec()))
            }
        }

        let registry = Arc::new(OxygenEnchantments::load(&mut Source).unwrap());
        for (names, supported) in [
            (["example:first", "example:other"], true),
            (["example:first", "example:second"], false),
            (["example:second", "example:first"], false),
        ] {
            let stack = ItemStack::new(
                "minecraft:diamond_pickaxe".into(),
                1,
                1,
                Tag::Compound(vec![
                    ("minecraft:damage".into(), Tag::Int(20)),
                    (
                        "minecraft:enchantments".into(),
                        Tag::Compound(
                            names
                                .into_iter()
                                .map(|name| (name.into(), Tag::Int(1)))
                                .collect(),
                        ),
                    ),
                ]),
            )
            .unwrap();
            let mut inventory = PlayerInventory::default();
            inventory.set_enchantments(Arc::clone(&registry));
            inventory.set_slot(PlayerSlot::Storage(0), Some(stack));
            let result = inventory.repair_with_experience(7, &mut LegacyRandom::new(1));
            if supported {
                let (remaining, repaired) = result.unwrap();
                assert_eq!(remaining, 0);
                assert_eq!(
                    repaired
                        .unwrap()
                        .slot(PlayerSlot::Storage(0))
                        .unwrap()
                        .components()
                        .get("minecraft:damage"),
                    Some(&Tag::Int(6))
                );
            } else {
                assert!(result.is_err());
                assert_eq!(
                    inventory
                        .slot(PlayerSlot::Storage(0))
                        .unwrap()
                        .components()
                        .get("minecraft:damage"),
                    Some(&Tag::Int(20))
                );
            }
        }
    }

    #[test]
    fn enchantment_effect_order_checks_rounding_and_random_consumption() {
        let ids = ["example:first", "example:second"].map(|id| (ResourceId::parse(id).unwrap(), 1));
        let random = LegacyRandom::new(17);
        let additive = |id: &ResourceId, _: u32, value: f32, _: &mut LegacyRandom| {
            Ok((value + if id.path == "first" { 1.0 } else { 2.0 }, true))
        };
        let (value, next) = resolve_enchantment_effect_order(&ids, 4.0, &random, additive).unwrap();
        assert_eq!(value, 7.0);
        assert_eq!(next.state(), random.state());

        // Floating-point addition is not associative at this magnitude.
        assert!(resolve_enchantment_effect_order(&ids, 16_777_216.0, &random, additive).is_err());
        let changed_random = |id: &ResourceId,
                              _: u32,
                              value: f32,
                              rng: &mut LegacyRandom|
         -> anyhow::Result<(f32, bool)> {
            if id.path == "first" {
                Ok((value + 1.0, true))
            } else {
                for _ in 0..value as u32 {
                    rng.next_float();
                }
                Ok((value, true))
            }
        };
        assert!(resolve_enchantment_effect_order(&ids, 1.0, &random, changed_random).is_err());
        assert_eq!(random.state(), LegacyRandom::new(17).state());
    }

    #[test]
    fn commuting_data_pack_effects_work_for_tools_armor_and_xp_repair() {
        use native_resources::packs::ResourceProvider;

        struct Source {
            non_commuting: bool,
        }
        impl ResourceProvider for Source {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, folder: &str) -> anyhow::Result<Vec<ResourceId>> {
                if folder == "enchantment" {
                    ["minecraft:efficiency", "minecraft:unbreaking"]
                        .into_iter()
                        .map(ResourceId::parse)
                        .collect()
                } else {
                    Ok(Vec::new())
                }
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                let value = if path.ends_with("/efficiency.json") {
                    1
                } else if path.ends_with("/unbreaking.json") {
                    2
                } else {
                    return Ok(None);
                };
                let effect = if self.non_commuting && value == 2 {
                    serde_json::json!({"type": "minecraft:multiply", "factor": 2})
                } else {
                    serde_json::json!({"type": "minecraft:add", "value": value})
                };
                Ok(Some(serde_json::to_vec(&serde_json::json!({
                    "slots": ["any"],
                    "effects": {
                        "minecraft:item_damage": [{"effect": effect}],
                        "minecraft:repair_with_xp": [{"effect": effect}]
                    }
                }))?))
            }
        }

        let registry = Arc::new(
            OxygenEnchantments::load(&mut Source {
                non_commuting: false,
            })
            .unwrap(),
        );
        let item = |name: &str, damage| {
            ItemStack::new(
                name.into(),
                1,
                1,
                Tag::Compound(vec![
                    ("minecraft:damage".into(), Tag::Int(damage)),
                    (
                        "minecraft:enchantments".into(),
                        Tag::Compound(vec![
                            ("minecraft:efficiency".into(), Tag::Int(1)),
                            ("minecraft:unbreaking".into(), Tag::Int(1)),
                        ]),
                    ),
                ]),
            )
            .unwrap()
        };
        let damage = |inventory: &PlayerInventory, slot| {
            inventory
                .slot(slot)
                .unwrap()
                .components()
                .get("minecraft:damage")
                .and_then(Tag::as_java_int)
                .unwrap_or(0)
        };

        let mut inventory = PlayerInventory::default();
        inventory.set_enchantments(Arc::clone(&registry));
        inventory.set_slot(
            PlayerSlot::Storage(0),
            Some(item("minecraft:iron_pickaxe", 0)),
        );
        let mut random = LegacyRandom::new(3);
        assert!(inventory.damage_selected_tool(1, &mut random));
        assert_eq!(damage(&inventory, PlayerSlot::Storage(0)), 4);
        assert_eq!(random.state(), LegacyRandom::new(3).state());

        inventory.set_slot(PlayerSlot::Armor(3), Some(item("minecraft:iron_boots", 0)));
        inventory
            .damage_equipped_armor(4.0, "minecraft:cactus", &mut random, Some(&registry), None)
            .unwrap();
        assert_eq!(damage(&inventory, PlayerSlot::Armor(3)), 4);
        inventory
            .change_equipped_item_damage(PlayerSlot::Armor(3), 1, false, &mut random)
            .unwrap();
        assert_eq!(damage(&inventory, PlayerSlot::Armor(3)), 8);
        assert_eq!(random.state(), LegacyRandom::new(3).state());

        // Keep one repairable slot so both candidate entries point to it.
        inventory.set_slot(PlayerSlot::Armor(3), None);
        inventory.set_slot(
            PlayerSlot::Storage(0),
            Some(item("minecraft:iron_pickaxe", 20)),
        );
        let mut expected_random = random.clone();
        expected_random.next_int_bound(2).unwrap();
        let (remaining, repaired) = inventory.repair_with_experience(7, &mut random).unwrap();
        assert_eq!(remaining, 0);
        assert_eq!(damage(&repaired.unwrap(), PlayerSlot::Storage(0)), 10);
        assert_eq!(random.state(), expected_random.state());
        assert_eq!(damage(&inventory, PlayerSlot::Storage(0)), 20);

        let ambiguous = Arc::new(
            OxygenEnchantments::load(&mut Source {
                non_commuting: true,
            })
            .unwrap(),
        );
        inventory.set_enchantments(Arc::clone(&ambiguous));
        inventory.set_slot(
            PlayerSlot::Storage(0),
            Some(item("minecraft:iron_pickaxe", 0)),
        );
        inventory.set_slot(PlayerSlot::Armor(3), Some(item("minecraft:iron_boots", 0)));
        let before = inventory.clone();
        let old_random = random.state();
        assert!(!inventory.damage_selected_tool(1, &mut random));
        assert!(
            inventory
                .damage_equipped_armor(4.0, "minecraft:cactus", &mut random, Some(&ambiguous), None)
                .is_err()
        );
        assert!(
            inventory
                .change_equipped_item_damage(PlayerSlot::Armor(3), 1, false, &mut random)
                .is_err()
        );
        assert_eq!(inventory, before);
        assert_eq!(random.state(), old_random);
    }

    #[test]
    fn multiple_random_enchantments_have_a_bounded_order_check() {
        use native_resources::packs::ResourceProvider;

        struct Source;
        impl ResourceProvider for Source {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, folder: &str) -> anyhow::Result<Vec<ResourceId>> {
                if folder == "enchantment" {
                    ["example:first", "example:second"]
                        .into_iter()
                        .map(ResourceId::parse)
                        .collect()
                } else {
                    Ok(Vec::new())
                }
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(path.starts_with("data/example/enchantment/").then(|| {
                    br#"{"slots":["any"],"effects":{"minecraft:item_damage":[{"effect":{"type":"minecraft:remove_binomial","chance":0}}]}}"#.to_vec()
                }))
            }
        }
        let mut inventory = PlayerInventory::default();
        inventory.set_enchantments(Arc::new(OxygenEnchantments::load(&mut Source).unwrap()));
        let item = |names: &[&str]| {
            ItemStack::new(
                "minecraft:iron_pickaxe".into(),
                1,
                1,
                Tag::Compound(vec![(
                    "minecraft:enchantments".into(),
                    Tag::Compound(
                        names
                            .iter()
                            .map(|name| ((*name).into(), Tag::Int(1)))
                            .collect(),
                    ),
                )]),
            )
            .unwrap()
        };
        let random = LegacyRandom::new(31);
        let mut expected = random.clone();
        for _ in 0..65_537 {
            expected.next_float();
        }
        let (damage, single_random) = inventory
            .apply_enchantment_damage(&item(&["example:first"]), 65_537.0, &random)
            .unwrap();
        assert_eq!(damage, 65_537.0);
        assert_eq!(single_random.state(), expected.state());
        assert!(
            inventory
                .apply_enchantment_damage(
                    &item(&["example:first", "example:second"]),
                    20_000.0,
                    &random,
                )
                .is_err()
        );
        assert_eq!(random.state(), LegacyRandom::new(31).state());
    }

    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn multiple_enchantment_effects_match_java_when_order_independent() {
        use native_resources::packs::ResourceProvider;
        use serde_json::{Value, json};
        use std::{path::PathBuf, process::Command};

        struct Source([Value; 2]);
        impl ResourceProvider for Source {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, folder: &str) -> anyhow::Result<Vec<ResourceId>> {
                if folder == "enchantment" {
                    ["example:first", "example:second"]
                        .into_iter()
                        .map(ResourceId::parse)
                        .collect()
                } else {
                    Ok(Vec::new())
                }
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                let index = if path.ends_with("/first.json") {
                    0
                } else if path.ends_with("/second.json") {
                    1
                } else {
                    return Ok(None);
                };
                let mut effects = serde_json::Map::new();
                for kind in ["item_damage", "repair_with_xp"] {
                    if let Some(effect) = self.0[index].get(kind) {
                        effects.insert(format!("minecraft:{kind}"), json!([{"effect": effect}]));
                    }
                }
                Ok(Some(serde_json::to_vec(&json!({
                    "slots": ["any"], "effects": effects
                }))?))
            }
        }

        let add = |n| json!({"type": "minecraft:add", "value": n});
        let multiply = |n| json!({"type": "minecraft:multiply", "factor": n});
        let binomial = || json!({"type": "minecraft:remove_binomial", "chance": 0.5});
        let specifications = [
            [
                json!({"item_damage": add(1), "repair_with_xp": add(1)}),
                json!({"item_damage": add(2), "repair_with_xp": add(2)}),
            ],
            [
                json!({"item_damage": multiply(2), "repair_with_xp": multiply(2)}),
                json!({"item_damage": multiply(3), "repair_with_xp": multiply(3)}),
            ],
            [
                json!({"item_damage": binomial()}),
                json!({"item_damage": binomial()}),
            ],
            [
                json!({"item_damage": binomial()}),
                json!({"item_damage": multiply(1)}),
            ],
        ];
        let ids = ["example:first", "example:second"].map(|id| (ResourceId::parse(id).unwrap(), 1));
        let mut cases = Vec::new();
        let mut expected = Vec::new();
        for specification in specifications {
            let registry =
                Arc::new(OxygenEnchantments::load(&mut Source(specification.clone())).unwrap());
            let mut inventory = PlayerInventory::default();
            inventory.set_enchantments(Arc::clone(&registry));
            let item = ItemStack::new(
                "minecraft:iron_pickaxe".into(),
                1,
                1,
                Tag::Compound(vec![(
                    "minecraft:enchantments".into(),
                    Tag::Compound(vec![
                        ("example:first".into(), Tag::Int(1)),
                        ("example:second".into(), Tag::Int(1)),
                    ]),
                )]),
            )
            .unwrap();
            for amount in [1, 3, 7, 20, 64] {
                for seed in [0, 1, 7, 19, 123, 999, -1, -42] {
                    let random = LegacyRandom::new(seed);
                    let (damage, mut damage_random) = inventory
                        .apply_enchantment_damage(&item, amount as f32, &random)
                        .unwrap();
                    let (repair, mut repair_random) = resolve_enchantment_effect_order(
                        &ids,
                        amount as f32,
                        &random,
                        |id, level, value, _| {
                            let next = registry.apply_repair_with_xp(id, level, value)?;
                            Ok((next.unwrap_or(value), next.is_some()))
                        },
                    )
                    .unwrap();
                    cases.push(json!({
                        "first": specification[0], "second": specification[1],
                        "amount": amount, "seed": seed,
                    }));
                    expected.push(json!({
                        "damage": damage as i32, "damage_next": damage_random.next_int(),
                        "repair": (repair as i32).max(0), "repair_next": repair_random.next_int(),
                    }));
                }
            }
        }

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let source = temp.path().join("MultipleEnchantmentEffectsOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/MultipleEnchantmentEffectsOracle.java"),
        )
        .unwrap();
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg(&source)
                .output()
                .unwrap(),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg("MultipleEnchantmentEffectsOracle")
                .arg(&input)
                .arg(&output)
                .output()
                .unwrap(),
        ] {
            assert!(
                command.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&command.stdout),
                String::from_utf8_lossy(&command.stderr)
            );
        }
        let actual: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(actual.len(), cases.len());
        for (index, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(actual, expected, "case {index}: {}", cases[index]);
        }
    }

    #[test]
    fn death_drops_honor_pack_curses_and_are_transactional_when_unknown() {
        use native_resources::packs::ResourceProvider;
        struct Source;
        impl ResourceProvider for Source {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, _: &str) -> anyhow::Result<Vec<ResourceId>> {
                Ok(vec![ResourceId::parse("example:vanishes")?])
            }
            fn read_data(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(Some(
                    br#"{"slots":["any"],"effects":{"minecraft:prevent_equipment_drop":{}}}"#
                        .to_vec(),
                ))
            }
        }
        let components = Tag::Compound(vec![(
            "minecraft:enchantments".into(),
            Tag::Compound(vec![("example:vanishes".into(), Tag::Int(1))]),
        )]);
        let cursed = ItemStack::new("minecraft:stone".into(), 1, 64, components).unwrap();
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(PlayerSlot::Storage(0), Some(cursed.clone()));
        inventory.set_slot(PlayerSlot::Storage(1), stack("minecraft:dirt", 2));
        let before = inventory.clone();
        assert!(inventory.take_death_drops(false).is_err());
        assert_eq!(inventory, before);
        inventory.set_enchantments(Arc::new(OxygenEnchantments::load(&mut Source).unwrap()));
        let drops = inventory.take_death_drops(false).unwrap();
        assert_eq!(drops.inventory.len(), 1);
        assert_eq!(drops.inventory[0].id(), "minecraft:dirt");
        assert!(drops.container_overflow.is_empty());
        assert!(inventory.slot(PlayerSlot::Storage(0)).is_none());

        let mut keep = PlayerInventory::default();
        keep.set_slot(PlayerSlot::Storage(0), Some(cursed));
        let kept = keep.take_death_drops(true).unwrap();
        assert!(kept.inventory.is_empty());
        assert!(kept.container_overflow.is_empty());
        assert!(keep.slot(PlayerSlot::Storage(0)).is_some());
    }

    #[test]
    fn equipment_removal_obeys_active_data_pack_effect_and_creative_mode() {
        use native_resources::packs::ResourceProvider;
        struct Data(bool);
        impl ResourceProvider for Data {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn list_data(&mut self, _: &str) -> anyhow::Result<Vec<ResourceId>> {
                Ok(vec![ResourceId::parse("example:custom_curse")?])
            }
            fn read_data(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                let effects = if self.0 {
                    serde_json::json!({"minecraft:prevent_armor_change":{}})
                } else {
                    serde_json::json!({})
                };
                Ok(Some(serde_json::to_vec(
                    &serde_json::json!({"slots":["armor"],"effects":effects}),
                )?))
            }
        }
        let components = Tag::Compound(vec![(
            "minecraft:enchantments".into(),
            Tag::Compound(vec![("example:custom_curse".into(), Tag::Int(1))]),
        )]);
        let item = ItemStack::new("minecraft:iron_helmet".into(), 1, 1, components).unwrap();
        for (prevent, creative, expected) in [
            (true, false, false),
            (true, true, true),
            (false, false, true),
        ] {
            let mut inventory = PlayerInventory::default();
            inventory.set_enchantments(Arc::new(
                OxygenEnchantments::load(&mut Data(prevent)).unwrap(),
            ));
            inventory.set_slot(PlayerSlot::Armor(0), Some(item.clone()));
            assert!(inventory.toggle());
            assert_eq!(
                inventory.click_with_mode(PlayerSlot::Armor(0), ClickButton::Primary, creative),
                expected
            );
            assert_eq!(inventory.cursor().is_some(), expected);
        }
    }

    fn stack(id: &str, count: u32) -> Option<ItemStack> {
        ItemStack::new(id.into(), count, 64, Tag::Compound(vec![]))
    }

    #[test]
    fn chest_clicks_and_close_preserve_contents_until_returned() {
        let mut inventory = PlayerInventory::default();
        let mut chest = std::array::from_fn(|_| None);
        chest[0] = stack("minecraft:stone", 8);
        let position = IVec3::new(2, 64, -3);
        assert!(inventory.open_chest(position, chest));
        assert!(inventory.click(PlayerSlot::Chest(0), ClickButton::Secondary));
        assert_eq!(inventory.cursor().unwrap().count(), 4);
        assert!(inventory.click(PlayerSlot::Storage(3), ClickButton::Primary));
        assert_eq!(inventory.slot(PlayerSlot::Storage(3)).unwrap().count(), 4);
        assert!(inventory.toggle());
        assert!(!inventory.ready_for_player_save());
        assert!(!inventory.open_chest(position, std::array::from_fn(|_| None)));
        assert!(!inventory.toggle());
        let (returned_position, other, slots) = inventory.take_closed_chest().unwrap();
        assert_eq!(returned_position, position);
        assert_eq!(other, None);
        assert_eq!(slots[0].as_ref().unwrap().count(), 4);
        assert!(inventory.ready_for_player_save());
    }

    #[test]
    fn max_stack_patch_uses_effective_component_equality() {
        let default =
            ItemStack::new("minecraft:stone".into(), 1, 64, Tag::Compound(vec![])).unwrap();
        let explicit = ItemStack::new(
            "minecraft:stone".into(),
            1,
            64,
            Tag::Compound(vec![("minecraft:max_stack_size".into(), Tag::Int(64))]),
        )
        .unwrap();
        assert!(default.same_item_and_components(&explicit));
        let inconsistent = ItemStack::new(
            "minecraft:stone".into(),
            1,
            64,
            Tag::Compound(vec![("minecraft:max_stack_size".into(), Tag::Int(99))]),
        )
        .unwrap();
        assert!(!default.same_item_and_components(&inconsistent));
        let custom = ItemStack::new(
            "minecraft:stone".into(),
            98,
            99,
            Tag::Compound(vec![("minecraft:max_stack_size".into(), Tag::Int(99))]),
        )
        .unwrap();
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(PlayerSlot::Storage(0), Some(custom.clone()));
        let mut dropped = Some(
            ItemStack::new("minecraft:stone".into(), 1, 99, custom.components.clone()).unwrap(),
        );
        assert!(inventory.pickup_stack(&mut dropped, false));
        assert_eq!(inventory.slot(PlayerSlot::Storage(0)).unwrap().count(), 99);
        assert!(dropped.is_none());
    }

    #[test]
    fn primary_and_secondary_move_merge_and_swap_without_losing_items() {
        let mut slot = stack("minecraft:stone", 5);
        let mut cursor = None;
        assert!(pickup(
            &mut slot,
            &mut cursor,
            ClickButton::Secondary,
            SlotRules::STANDARD
        ));
        assert_eq!(slot.as_ref().unwrap().count(), 2);
        assert_eq!(cursor.as_ref().unwrap().count(), 3);
        assert!(pickup(
            &mut slot,
            &mut cursor,
            ClickButton::Secondary,
            SlotRules::STANDARD
        ));
        assert_eq!(slot.as_ref().unwrap().count(), 3);
        assert_eq!(cursor.as_ref().unwrap().count(), 2);
        cursor = stack("minecraft:dirt", 10);
        assert!(pickup(
            &mut slot,
            &mut cursor,
            ClickButton::Primary,
            SlotRules::STANDARD
        ));
        assert_eq!(slot.as_ref().unwrap().id(), "minecraft:dirt");
        assert_eq!(cursor.as_ref().unwrap().count(), 3);
    }

    #[test]
    fn component_maps_compare_by_content_and_nested_compound_order() {
        let a = Tag::Compound(vec![
            ("a".into(), Tag::Int(1)),
            (
                "b".into(),
                Tag::Compound(vec![("x".into(), Tag::Int(2)), ("y".into(), Tag::Int(3))]),
            ),
        ]);
        let b = Tag::Compound(vec![
            (
                "b".into(),
                Tag::Compound(vec![("y".into(), Tag::Int(3)), ("x".into(), Tag::Int(2))]),
            ),
            ("a".into(), Tag::Int(1)),
        ]);
        let a = ItemStack::new("minecraft:stone".into(), 1, 64, a).unwrap();
        let b = ItemStack::new("minecraft:stone".into(), 2, 64, b).unwrap();
        assert!(a.same_item_and_components(&b));
    }

    #[test]
    fn closing_returns_cursor_and_crafting_inputs_to_storage() {
        let mut inventory = PlayerInventory::demo();
        assert!(inventory.toggle());
        assert!(inventory.click(PlayerSlot::Storage(0), ClickButton::Secondary));
        assert!(inventory.click(PlayerSlot::Crafting(0), ClickButton::Primary));
        assert_eq!(inventory.slot(PlayerSlot::Crafting(0)).unwrap().count(), 32);
        assert!(inventory.toggle());
        assert!(!inventory.is_open());
        assert!(inventory.cursor().is_none());
        assert!(inventory.slot(PlayerSlot::Crafting(0)).is_none());
        assert_eq!(inventory.slot(PlayerSlot::Storage(0)).unwrap().count(), 64);
    }

    #[test]
    fn closing_with_no_room_preserves_every_item_until_drops_are_supported() {
        let mut inventory = PlayerInventory::default();
        for index in 0..36 {
            inventory.set_slot(PlayerSlot::Storage(index), stack("minecraft:stone", 64));
        }
        inventory.set_slot(PlayerSlot::Crafting(0), stack("minecraft:dirt", 1));
        assert!(inventory.toggle());
        let before = inventory.clone();
        assert!(!inventory.toggle());
        assert_eq!(inventory, before);
        assert!(inventory.is_open());
    }

    #[test]
    fn unresolved_items_remain_untouched_by_pickup() {
        let mut inventory = PlayerInventory::default();
        let item =
            ItemStack::unresolved("minecraft:bundle".into(), 1, Tag::Compound(vec![])).unwrap();
        inventory.set_slot(PlayerSlot::Storage(0), Some(item.clone()));
        assert!(inventory.toggle());
        assert!(!inventory.click(PlayerSlot::Storage(0), ClickButton::Primary));
        assert_eq!(inventory.slot(PlayerSlot::Storage(0)), Some(&item));
        assert!(inventory.cursor().is_none());
    }

    #[test]
    fn ordinary_sword_and_food_can_move_without_losing_component_data() {
        let patch = Tag::Compound(vec![
            ("minecraft:damage".into(), Tag::Int(23)),
            (
                "minecraft:custom_data".into(),
                Tag::Compound(vec![("owner".into(), Tag::Int(7))]),
            ),
        ]);
        let sword = ItemStack::new("minecraft:diamond_sword".into(), 1, 1, patch.clone()).unwrap();
        let apples =
            ItemStack::new("minecraft:apple".into(), 10, 64, Tag::Compound(vec![])).unwrap();
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(PlayerSlot::Storage(0), Some(sword));
        inventory.set_slot(PlayerSlot::Storage(9), Some(apples));
        assert!(inventory.toggle());
        assert!(inventory.click(PlayerSlot::Storage(0), ClickButton::Primary));
        assert_eq!(inventory.cursor().unwrap().components(), &patch);
        assert!(inventory.click(PlayerSlot::Storage(1), ClickButton::Secondary));
        assert_eq!(
            inventory.slot(PlayerSlot::Storage(1)).unwrap().components(),
            &patch
        );
        assert!(inventory.click(PlayerSlot::Storage(9), ClickButton::Secondary));
        assert_eq!(inventory.cursor().unwrap().count(), 5);
        assert!(inventory.toggle());
        assert_eq!(inventory.slot(PlayerSlot::Storage(9)).unwrap().count(), 10);
        assert!(inventory.select(1));
        let mut thrown = inventory.drop_selected(false);
        assert_eq!(thrown.as_ref().unwrap().components(), &patch);
        assert!(inventory.pickup_stack(&mut thrown, false));
        assert!(thrown.is_none());
        assert_eq!(
            inventory.slot(PlayerSlot::Storage(0)).unwrap().components(),
            &patch
        );
    }

    #[test]
    fn unknown_or_inventory_affecting_patches_stay_unresolved() {
        let damage = Tag::Compound(vec![("minecraft:damage".into(), Tag::Int(42))]);
        assert_eq!(saved_item_max("minecraft:diamond_sword", &damage), Some(1));
        assert_eq!(saved_item_max("minecraft:stone", &damage), None);
        let altered_tool = Tag::Compound(vec![
            ("minecraft:damage".into(), Tag::Int(42)),
            ("minecraft:max_stack_size".into(), Tag::Int(16)),
        ]);
        assert_eq!(
            saved_item_max("minecraft:diamond_sword", &altered_tool),
            None
        );
        let equipment = Tag::Compound(vec![("minecraft:equippable".into(), Tag::Compound(vec![]))]);
        assert_eq!(saved_item_max("minecraft:apple", &equipment), None);
        assert_eq!(
            saved_item_max("minecraft:bundle", &Tag::Compound(vec![])),
            None
        );
        assert_eq!(
            ordinary_item_default_max("minecraft:stripped_oak_planks"),
            None
        );
        assert_eq!(ordinary_item_default_max("other:diamond_sword"), None);
    }

    #[test]
    fn buried_treasure_item_defaults_and_water_breathing_potion_patch() {
        for id in [
            "minecraft:heart_of_the_sea",
            "minecraft:tnt",
            "minecraft:prismarine_crystals",
        ] {
            assert_eq!(ordinary_item_default_max(id), Some(64));
        }
        for id in [
            "minecraft:potion",
            "minecraft:copper_nautilus_armor",
            "minecraft:iron_nautilus_armor",
            "minecraft:golden_nautilus_armor",
            "minecraft:diamond_nautilus_armor",
        ] {
            assert_eq!(ordinary_item_default_max(id), Some(1));
            assert_eq!(ordinary_item_default_durability(id), None);
        }
        assert_eq!(ordinary_item_default_max("minecraft:iron_spear"), Some(1));
        assert_eq!(
            ordinary_item_default_durability("minecraft:iron_spear"),
            Some(250)
        );
        let potion = Tag::Compound(vec![(
            "minecraft:potion_contents".into(),
            Tag::Compound(vec![(
                "potion".into(),
                Tag::String("minecraft:water_breathing".into()),
            )]),
        )]);
        assert_eq!(saved_item_max("minecraft:potion", &potion), Some(1));
        assert_eq!(saved_item_max("minecraft:stone", &potion), None);
        let unknown = Tag::Compound(vec![(
            "minecraft:potion_contents".into(),
            Tag::Compound(vec![(
                "potion".into(),
                Tag::String("example:unknown".into()),
            )]),
        )]);
        assert_eq!(saved_item_max("minecraft:potion", &unknown), None);
    }

    #[test]
    fn compact_potion_contents_match_records_for_inventory_and_water_use() {
        let compact = |id: &str| {
            Tag::Compound(vec![(
                "minecraft:potion_contents".into(),
                Tag::String(id.into()),
            )])
        };
        let expanded = |id: &str| {
            Tag::Compound(vec![(
                "minecraft:potion_contents".into(),
                Tag::Compound(vec![("potion".into(), Tag::String(id.into()))]),
            )])
        };
        let compact_speed = compact("swiftness");
        let full_speed = expanded("minecraft:swiftness");
        assert_eq!(
            saved_item_max("minecraft:tipped_arrow", &compact_speed),
            Some(64)
        );
        assert_eq!(
            crate::survival::potion_color(&compact_speed),
            crate::survival::potion_color(&full_speed)
        );
        let short = ItemStack::new(
            "minecraft:tipped_arrow".into(),
            7,
            64,
            compact_speed.clone(),
        )
        .unwrap();
        let full =
            ItemStack::new("minecraft:tipped_arrow".into(), 8, 64, full_speed.clone()).unwrap();
        assert!(short.same_item_and_components(&full));
        assert!(!short.same_item_and_components(
            &ItemStack::new("minecraft:tipped_arrow".into(), 1, 64, compact("poison")).unwrap()
        ));
        let mut different = full_speed.clone();
        if let Tag::Compound(fields) = &mut different {
            fields.push((
                "minecraft:custom_data".into(),
                Tag::Compound(vec![("marker".into(), Tag::Int(1))]),
            ));
        }
        assert!(!short.same_item_and_components(
            &ItemStack::new("minecraft:tipped_arrow".into(), 1, 64, different).unwrap()
        ));
        let customized = |id: &str, empty: bool| {
            let mut contents = vec![
                ("potion".into(), Tag::String(id.into())),
                ("custom_color".into(), Tag::Int(0x123456)),
                ("custom_name".into(), Tag::String("test.potion".into())),
            ];
            if empty {
                contents.push((
                    "custom_effects".into(),
                    Tag::List {
                        element_type: native_persistence::nbt::TagType::End,
                        values: vec![],
                    },
                ));
            }
            Tag::Compound(vec![(
                "minecraft:potion_contents".into(),
                Tag::Compound(contents),
            )])
        };
        let first = customized("swiftness", false);
        let second = customized("minecraft:swiftness", true);
        assert_eq!(crate::survival::potion_color(&first), Some(0x123456));
        assert!(
            ItemStack::new("minecraft:tipped_arrow".into(), 1, 64, first)
                .unwrap()
                .same_item_and_components(
                    &ItemStack::new("minecraft:tipped_arrow".into(), 1, 64, second).unwrap()
                )
        );
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(PlayerSlot::Storage(0), Some(full.clone()));
        let mut dropped = Some(short.clone());
        assert!(inventory.pickup_stack(&mut dropped, false));
        assert!(dropped.is_none());
        let merged = inventory.slot(PlayerSlot::Storage(0)).unwrap();
        assert_eq!(merged.count(), 15);
        assert_eq!(merged.components(), &full_speed);
        assert!(validate_item_balance([&short, &full], [merged]).is_ok());

        for creative in [false, true] {
            let mut inventory = PlayerInventory::default();
            let water = compact("minecraft:water");
            inventory.set_slot(
                PlayerSlot::Storage(0),
                Some(ItemStack::new("minecraft:potion".into(), 1, 1, water.clone()).unwrap()),
            );
            assert!(
                inventory
                    .empty_water_bottle(PlayerSlot::Storage(0), creative)
                    .is_some()
            );
            if creative {
                assert_eq!(
                    inventory.slot(PlayerSlot::Storage(0)).unwrap().components(),
                    &water
                );
            } else {
                assert_eq!(
                    inventory.slot(PlayerSlot::Storage(0)).unwrap().id(),
                    "minecraft:glass_bottle"
                );
            }
        }
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(
            PlayerSlot::Storage(0),
            Some(
                ItemStack::new("minecraft:potion".into(), 1, 1, customized("water", true)).unwrap(),
            ),
        );
        assert!(
            inventory
                .empty_water_bottle(PlayerSlot::Storage(0), false)
                .is_some()
        );
        let unsupported = Tag::Compound(vec![(
            "minecraft:potion_contents".into(),
            Tag::Compound(vec![
                ("potion".into(), Tag::String("minecraft:water".into())),
                (
                    "custom_effects".into(),
                    Tag::List {
                        element_type: native_persistence::nbt::TagType::Compound,
                        values: vec![Tag::Compound(vec![(
                            "id".into(),
                            Tag::String("minecraft:wither".into()),
                        )])],
                    },
                ),
            ]),
        )]);
        assert_eq!(saved_item_max("minecraft:potion", &unsupported), None);
        assert_eq!(
            saved_item_max("minecraft:potion", &compact("example:water")),
            None
        );
    }

    #[test]
    fn enchanted_tipped_arrows_merge_equivalent_potion_encodings() {
        let components = |potion: Tag, level: i32| {
            Tag::Compound(vec![
                ("minecraft:potion_contents".into(), potion),
                (
                    "minecraft:enchantments".into(),
                    Tag::Compound(vec![("minecraft:sharpness".into(), Tag::Int(level))]),
                ),
            ])
        };
        let compact = components(Tag::String("swiftness".into()), 2);
        let expanded = components(
            Tag::Compound(vec![(
                "potion".into(),
                Tag::String("minecraft:swiftness".into()),
            )]),
            2,
        );
        let different = components(Tag::String("swiftness".into()), 3);
        let left = ItemStack::new("minecraft:tipped_arrow".into(), 7, 64, compact).unwrap();
        let right =
            ItemStack::new("minecraft:tipped_arrow".into(), 8, 64, expanded.clone()).unwrap();
        let other = ItemStack::new("minecraft:tipped_arrow".into(), 1, 64, different).unwrap();
        assert!(left.same_item_and_components(&right));
        assert!(!left.same_item_and_components(&other));
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(PlayerSlot::Storage(0), Some(right.clone()));
        let mut dropped = Some(left.clone());
        assert!(inventory.pickup_stack(&mut dropped, false));
        assert!(dropped.is_none());
        let merged = inventory.slot(PlayerSlot::Storage(0)).unwrap();
        assert_eq!(merged.count(), 15);
        assert_eq!(merged.components(), &expanded);
        assert!(validate_item_balance([&left, &right], [merged]).is_ok());
    }

    #[test]
    fn custom_potion_effects_compare_and_merge_without_losing_components() {
        use native_persistence::nbt::TagType;
        let components = |id: &str, duration: i32, explicit_defaults: bool| {
            let mut effect = vec![
                ("id".into(), Tag::String(id.into())),
                ("duration".into(), Tag::Int(duration)),
            ];
            if explicit_defaults {
                effect.extend([
                    ("amplifier".into(), Tag::Byte(0)),
                    ("ambient".into(), Tag::Byte(0)),
                    ("show_particles".into(), Tag::Byte(1)),
                    ("show_icon".into(), Tag::Byte(1)),
                ]);
            }
            Tag::Compound(vec![(
                "minecraft:potion_contents".into(),
                Tag::Compound(vec![(
                    "custom_effects".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![Tag::Compound(effect)],
                    },
                )]),
            )])
        };
        let short_components = components("speed", 100, false);
        let full_components = components("minecraft:speed", 100, true);
        assert_eq!(
            saved_item_max("minecraft:tipped_arrow", &short_components),
            Some(64)
        );
        let short =
            ItemStack::new("minecraft:tipped_arrow".into(), 7, 64, short_components).unwrap();
        let full = ItemStack::new(
            "minecraft:tipped_arrow".into(),
            8,
            64,
            full_components.clone(),
        )
        .unwrap();
        let different = ItemStack::new(
            "minecraft:tipped_arrow".into(),
            1,
            64,
            components("speed", 101, false),
        )
        .unwrap();
        assert!(short.same_item_and_components(&full));
        assert!(!short.same_item_and_components(&different));
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(PlayerSlot::Storage(0), Some(full.clone()));
        let mut dropped = Some(short.clone());
        assert!(inventory.pickup_stack(&mut dropped, false));
        assert!(dropped.is_none());
        let merged = inventory.slot(PlayerSlot::Storage(0)).unwrap();
        assert_eq!(merged.count(), 15);
        assert_eq!(merged.components(), &full_components);
        assert!(validate_item_balance([&short, &full], [merged]).is_ok());
    }

    #[test]
    fn trial_supply_potion_items_keep_components_and_supported_colors() {
        for (potion, color) in [
            ("poison", 0x87a363),
            ("slowness", 0x8bafe0),
            ("regeneration", 0xcd5cab),
            ("strength", 0xffc700),
        ] {
            for (id, max) in [("minecraft:potion", 1), ("minecraft:tipped_arrow", 64)] {
                let components = Tag::Compound(vec![(
                    "minecraft:potion_contents".into(),
                    Tag::Compound(vec![(
                        "potion".into(),
                        Tag::String(format!("minecraft:{potion}").as_str().into()),
                    )]),
                )]);
                assert_eq!(saved_item_max(id, &components), Some(max));
                assert_eq!(crate::survival::potion_color(&components), Some(color));
                let item = ItemStack::new(id.into(), 1, max, components.clone()).unwrap();
                assert!(basic_pickup_supported(&item));
                if id == "minecraft:potion"
                    && potion != "poison"
                    && potion != "regeneration"
                    && potion != "slowness"
                {
                    assert!(crate::survival::food_properties(&item).is_none());
                }
            }
        }
        for (id, max) in [
            ("minecraft:arrow", 64),
            ("minecraft:tipped_arrow", 64),
            ("minecraft:moss_block", 64),
            ("minecraft:tuff", 64),
            ("minecraft:milk_bucket", 1),
        ] {
            assert_eq!(saved_item_max(id, &Tag::Compound(vec![])), Some(max));
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn trial_supply_potion_items_match_java_prototypes() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        native_resources::packs::ResourceStack::open(&game).unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for lib in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = lib["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("PotionItemsOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/PotionItemsOracle.java"),
        )
        .unwrap();
        for (command, oracle) in [
            (
                Command::new(java.join("javac.exe"))
                    .arg("-cp")
                    .arg(&cp)
                    .arg(&source),
                false,
            ),
            (
                Command::new(java.join("java.exe"))
                    .arg("-cp")
                    .arg(&cp)
                    .arg("PotionItemsOracle"),
                true,
            ),
        ] {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            if oracle {
                let output = String::from_utf8(result.stdout).unwrap();
                for id in ["minecraft:potion", "minecraft:tipped_arrow"] {
                    for potion in ["poison", "slowness", "regeneration", "strength"] {
                        let components = Tag::Compound(vec![(
                            "minecraft:potion_contents".into(),
                            Tag::Compound(vec![(
                                "potion".into(),
                                Tag::String(format!("minecraft:{potion}").as_str().into()),
                            )]),
                        )]);
                        let max = saved_item_max(id, &components).unwrap();
                        let color = crate::survival::potion_color(&components).unwrap();
                        let expected = format!(
                            "P {id} minecraft:{potion} {max} {color:06x} {{components:{{\"minecraft:potion_contents\":{{potion:\"minecraft:{potion}\"}}}},count:1,id:\"{id}\"}}"
                        );
                        assert!(output.lines().any(|line| line == expected), "{expected}");
                    }
                }
                for id in ["minecraft:potion", "minecraft:tipped_arrow"] {
                    for potion in [
                        "water",
                        "swiftness",
                        "poison",
                        "slowness",
                        "regeneration",
                        "strength",
                    ] {
                        let short = Tag::Compound(vec![(
                            "minecraft:potion_contents".into(),
                            Tag::String(format!("minecraft:{potion}").as_str().into()),
                        )]);
                        let long = Tag::Compound(vec![(
                            "minecraft:potion_contents".into(),
                            Tag::Compound(vec![(
                                "potion".into(),
                                Tag::String(format!("minecraft:{potion}").as_str().into()),
                            )]),
                        )]);
                        let max = saved_item_max(id, &short).unwrap();
                        let left = ItemStack::new(id.into(), 1, max, short.clone()).unwrap();
                        let right = ItemStack::new(id.into(), 1, max, long).unwrap();
                        let color = crate::survival::potion_color(&short).unwrap_or(0x385dc6);
                        let expected = format!(
                            "S {id} minecraft:{potion} {max} {color:06x} {}",
                            left.same_item_and_components(&right)
                        );
                        assert!(output.lines().any(|line| line == expected), "{expected}");
                        let add_enchantment = |components: &Tag, level: i32| {
                            let Tag::Compound(mut fields) = components.clone() else {
                                unreachable!()
                            };
                            fields.push((
                                "minecraft:enchantments".into(),
                                Tag::Compound(vec![(
                                    "minecraft:sharpness".into(),
                                    Tag::Int(level),
                                )]),
                            ));
                            Tag::Compound(fields)
                        };
                        let enchanted = ItemStack::new(
                            id.into(),
                            1,
                            max,
                            add_enchantment(left.components(), 2),
                        )
                        .unwrap();
                        let canonical = ItemStack::new(
                            id.into(),
                            1,
                            max,
                            add_enchantment(right.components(), 2),
                        )
                        .unwrap();
                        let other = ItemStack::new(
                            id.into(),
                            1,
                            max,
                            add_enchantment(right.components(), 3),
                        )
                        .unwrap();
                        let expected = format!(
                            "A {id} minecraft:{potion} {} {} {}",
                            enchanted.same_item_and_components(&canonical),
                            enchanted.same_item_and_components(&other),
                            enchanted.same_item_and_components(&right)
                        );
                        assert!(output.lines().any(|line| line == expected), "{expected}");
                        let empty = Tag::Compound(vec![(
                            "minecraft:potion_contents".into(),
                            Tag::Compound(vec![
                                (
                                    "potion".into(),
                                    Tag::String(format!("minecraft:{potion}").as_str().into()),
                                ),
                                (
                                    "custom_effects".into(),
                                    Tag::List {
                                        element_type: native_persistence::nbt::TagType::End,
                                        values: vec![],
                                    },
                                ),
                            ]),
                        )]);
                        let empty = ItemStack::new(
                            id.into(),
                            1,
                            saved_item_max(id, &empty).unwrap(),
                            empty,
                        )
                        .unwrap();
                        let expected = format!(
                            "E {id} minecraft:{potion} {}",
                            left.same_item_and_components(&empty)
                        );
                        assert!(output.lines().any(|line| line == expected), "{expected}");
                        let custom = Tag::Compound(vec![(
                            "minecraft:potion_contents".into(),
                            Tag::Compound(vec![
                                (
                                    "potion".into(),
                                    Tag::String(format!("minecraft:{potion}").as_str().into()),
                                ),
                                ("custom_color".into(), Tag::Int(0x123456)),
                                ("custom_name".into(), Tag::String("test.potion".into())),
                                (
                                    "custom_effects".into(),
                                    Tag::List {
                                        element_type: native_persistence::nbt::TagType::End,
                                        values: vec![],
                                    },
                                ),
                            ]),
                        )]);
                        let customized = ItemStack::new(
                            id.into(),
                            1,
                            saved_item_max(id, &custom).unwrap(),
                            custom.clone(),
                        )
                        .unwrap();
                        let expected = format!(
                            "C {id} minecraft:{potion} {:06x} {} {}",
                            crate::survival::potion_color(&custom).unwrap(),
                            left.same_item_and_components(&customized),
                            customized.same_item_and_components(&customized)
                        );
                        assert!(output.lines().any(|line| line == expected), "{expected}");
                    }
                }
                for id in [
                    "minecraft:arrow",
                    "minecraft:tipped_arrow",
                    "minecraft:moss_block",
                    "minecraft:tuff",
                    "minecraft:milk_bucket",
                ] {
                    let max = ordinary_item_default_max(id).unwrap();
                    assert!(output.lines().any(|line| line == format!("I {id} {max}")));
                }
            }
        }
    }
}
