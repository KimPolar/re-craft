import java.util.List;
import java.util.Objects;
import java.util.Set;
import java.util.TreeMap;
import net.minecraft.SharedConstants;
import net.minecraft.commands.arguments.blocks.BlockStateParser;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.IntTag;
import net.minecraft.nbt.ListTag;
import net.minecraft.nbt.NbtUtils;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.EmptyBlockGetter;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.Rotation;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.structure.BoundingBox;
import net.minecraft.world.level.levelgen.structure.templatesystem.StructurePlaceSettings;
import net.minecraft.world.level.levelgen.structure.templatesystem.StructureTemplate;

public class OceanRuinJigsawOracle {
    private static ListTag ints(int... values) {
        var result = new ListTag();
        for (int value : values) result.add(IntTag.valueOf(value));
        return result;
    }

    private static CompoundTag block(int x, int y, int z, int state, String finalState) {
        var result = new CompoundTag();
        result.put("pos", ints(x, y, z));
        result.putInt("state", state);
        if (finalState != null) {
            var nbt = new CompoundTag();
            if (!finalState.equals("<missing>")) nbt.putString("final_state", finalState);
            result.put("nbt", nbt);
        }
        return result;
    }

    private static String key(BlockState state) {
        var properties = new TreeMap<String, String>();
        state.getValues().forEach(value -> properties.put(value.property().getName(), value.valueName()));
        var result = new StringBuilder(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
        properties.forEach((name, value) -> result.append(name).append('=').append(value).append(';'));
        return result.toString();
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();

        // These are the states admitted by the Rust ocean-ruin placement path.
        // A flag-3 final-state write schedules the magma block's position above;
        // every other admitted state must have no such postprocessing position.
        var solids = Set.of("bricks", "chiseled_sandstone", "chiseled_stone_bricks",
            "cobblestone", "cracked_stone_bricks", "cut_sandstone", "dark_oak_planks",
            "gravel", "light_blue_terracotta", "magma_block", "mossy_cobblestone",
            "mossy_stone_bricks", "obsidian", "polished_diorite", "polished_granite",
            "prismarine", "sand", "sandstone", "sea_lantern", "spruce_planks", "stone",
            "stone_bricks", "air", "cave_air", "void_air");
        for (var type : BuiltInRegistries.BLOCK) {
            var id = BuiltInRegistries.BLOCK.getKey(type);
            if (!id.getNamespace().equals("minecraft")) continue;
            var name = id.getPath();
            if (!solids.contains(name) && !name.endsWith("_stairs") && !name.endsWith("_glazed_terracotta")) continue;
            for (var state : type.getStateDefinition().getPossibleStates()) {
                var actual = state.getPostProcessPos(EmptyBlockGetter.INSTANCE, BlockPos.ZERO);
                var expected = type == Blocks.MAGMA_BLOCK ? BlockPos.ZERO.above() : null;
                if (!Objects.equals(actual, expected)) throw new AssertionError(state + " -> " + actual);
            }
        }

        var root = new CompoundTag();
        root.put("size", ints(3, 2, 2));
        var palette = new ListTag();
        palette.add(NbtUtils.writeBlockState(Blocks.JIGSAW.defaultBlockState()));
        palette.add(NbtUtils.writeBlockState(Blocks.STONE_BRICKS.defaultBlockState()));
        root.put("palette", palette);
        var blocks = new ListTag();
        blocks.add(block(2, 0, 0, 0, "minecraft:stone_bricks"));
        blocks.add(block(1, 0, 0, 0, "minecraft:stone_bricks[not_a_property=true]"));
        blocks.add(block(0, 1, 0, 0, "<missing>"));
        blocks.add(block(1, 1, 0, 0, null));
        blocks.add(block(0, 0, 1, 0, "minecraft:magma_block"));
        blocks.add(block(1, 0, 1, 0, "minecraft:stone_brick_stairs[facing=east,waterlogged=true]"));
        blocks.add(block(2, 1, 1, 1, null));
        root.put("blocks", blocks);
        root.put("entities", new ListTag());
        var template = new StructureTemplate();
        template.load(BuiltInRegistries.BLOCK, root);
        var origin = new BlockPos(10, 20, -5);
        out.println("BEGIN_RESULT");
        for (var rotation : Rotation.values()) for (int clip = 0; clip < 2; clip++) {
            var bounds = clip == 0 ? new BoundingBox(-100, -64, -100, 100, 320, 100)
                : new BoundingBox(10, 19, -5, 10, 22, -4);
            var settings = new StructurePlaceSettings().setRotation(rotation).setBoundingBox(bounds);
            var markers = template.filterBlocks(origin, settings, Blocks.JIGSAW).stream()
                .filter(info -> info.nbt() != null).toList();
            out.printf("CASE %d %d %d%n", rotation.ordinal(), clip, markers.size());
            for (var marker : markers) {
                var state = Blocks.AIR.defaultBlockState();
                try {
                    state = BlockStateParser.parseForBlock(BuiltInRegistries.BLOCK,
                        marker.nbt().getStringOr("final_state", "minecraft:air"), true).blockState();
                } catch (com.mojang.brigadier.exceptions.CommandSyntaxException ignored) { }
                var pos = marker.pos();
                out.printf("MARK %d %d %d %s%n", pos.getX(), pos.getY(), pos.getZ(), key(state));
            }
        }
        out.println("END_RESULT");
    }
}
