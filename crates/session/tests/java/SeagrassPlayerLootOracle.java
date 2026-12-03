import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.*;
import com.google.gson.*;
import com.mojang.serialization.JsonOps;
import net.minecraft.SharedConstants;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.resources.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.util.context.ContextMap;
import net.minecraft.world.RandomSequence;
import net.minecraft.world.item.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.DoubleBlockHalf;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.level.storage.loot.*;
import net.minecraft.world.level.storage.loot.parameters.LootContextParams;

/** Execute the installed loot tables in the observed player/callback order. */
public class SeagrassPlayerLootOracle {
    static class World extends ClientLevel {
        RandomSource random;
        World() { super(null, null, null, null, 0, 0, null, false, 0L, 0); }
        @Override public boolean isClientSide() { return true; }
        @Override public RandomSource getRandom() { return random; }
    }

    static LootTable table(String block, RegistryOps<com.google.gson.JsonElement> ops) throws Exception {
        String path = "data/minecraft/loot_table/blocks/" + block + ".json";
        try (var stream = SeagrassPlayerLootOracle.class.getClassLoader().getResourceAsStream(path)) {
            if (stream == null) throw new AssertionError("missing " + path);
            return LootTable.DIRECT_CODEC.parse(ops, JsonParser.parseReader(new InputStreamReader(stream, StandardCharsets.UTF_8))).getOrThrow();
        }
    }

    static List<ItemStack> drop(LootTable table, BlockState block, ItemStack tool, RandomSource random,
                                net.minecraft.core.HolderLookup.Provider registries) throws Exception {
        var params = new LootParams(null, ContextMap.builder()
            .set(LootContextParams.TOOL, tool).set(LootContextParams.BLOCK_STATE, block).build(), Map.of(), 0.0f);
        var constructor = LootContext.class.getDeclaredConstructors()[0]; constructor.setAccessible(true);
        var context = (LootContext) constructor.newInstance(params, random, registries);
        var drops = new ArrayList<ItemStack>(); table.getRandomItemsRaw(context, drops::add); return drops;
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var registries = VanillaRegistries.createReloadableLookup(VanillaRegistries.createWorldLookup());
        for (var initializer : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(registries)) initializer.apply();
        var ops = RegistryOps.create(JsonOps.INSTANCE, registries);
        var shortTable = table("seagrass", ops); var tallTable = table("tall_seagrass", ops);
        var customTable = LootTable.DIRECT_CODEC.parse(ops, JsonParser.parseString(
            "{\"type\":\"minecraft:block\",\"random_sequence\":\"example:shared\",\"pools\":[{\"rolls\":1,\"entries\":[{\"type\":\"minecraft:item\",\"name\":\"minecraft:seagrass\"},{\"type\":\"minecraft:item\",\"name\":\"minecraft:kelp\"}]}]}"
        )).getOrThrow();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); field.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) field.get(null)).allocateInstance(World.class);
        out.println("BEGIN_RESULT");
        for (boolean custom : new boolean[] {false, true})
        for (long seed : new long[] {0, 1, 42, -17, 123456789}) for (int part = 0; part < 3; part++)
        for (boolean creative : new boolean[] {false, true}) for (boolean shears : new boolean[] {false, true})
        for (boolean enabled : new boolean[] {false, true}) {
            String name = part == 0 ? "seagrass" : "tall_seagrass";
            String sequenceId = custom ? "example:shared" : "minecraft:blocks/" + name;
            var sequence = new RandomSequence(seed, Identifier.parse(sequenceId)).random();
            world.random = new LegacyRandomSource(9182);
            var block = part == 0 ? Blocks.SEAGRASS.defaultBlockState()
                : Blocks.TALL_SEAGRASS.defaultBlockState().setValue(DoublePlantBlock.HALF, part == 2 ? DoubleBlockHalf.UPPER : DoubleBlockHalf.LOWER);
            var paired = part == 0 ? block : block.setValue(DoublePlantBlock.HALF, part == 2 ? DoubleBlockHalf.LOWER : DoubleBlockHalf.UPPER);
            var table = custom ? customTable : part == 0 ? shortTable : tallTable;
            var results = new JsonArray();
            if (!creative) {
                for (var stack : drop(table, block, shears ? new ItemStack(Items.SHEARS) : ItemStack.EMPTY, sequence, registries)) {
                    if (!stack.isEmpty()) {
                        Block.popResource(world, new BlockPos(8, part == 2 ? 11 : 10, 8), stack);
                        if (enabled) { var item = new JsonArray(); item.add(BuiltInRegistries.ITEM.getKey(stack.getItem()).toString()); item.add(stack.getCount()); results.add(item); }
                    }
                }
            }
            if (part != 0) {
                var automaticBlock = part == 2 && creative ? block : paired;
                for (var stack : drop(table, automaticBlock, ItemStack.EMPTY, sequence, registries)) {
                    if (!stack.isEmpty()) {
                        Block.popResource(world, new BlockPos(8, part == 2 && !creative ? 10 : 11, 8), stack);
                        if (enabled) { var item = new JsonArray(); item.add(BuiltInRegistries.ITEM.getKey(stack.getItem()).toString()); item.add(stack.getCount()); results.add(item); }
                    }
                }
            }
            var row = new JsonObject(); row.addProperty("custom", custom); row.addProperty("seed", seed); row.addProperty("part", part);
            row.addProperty("creative", creative); row.addProperty("shears", shears); row.addProperty("enabled", enabled);
            row.add("drops", results); row.addProperty("sequenceNext", sequence.nextLong()); row.addProperty("levelNext", world.random.nextDouble());
            row.addProperty("touched", !creative || part != 0); out.println(row);
        }
        out.println("END_RESULT");
    }
}
