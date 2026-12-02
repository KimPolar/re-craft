import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.lighting.LevelLightEngine;

/** Observe ProtoChunk's light callbacks around the INITIALIZE_LIGHT boundary. */
public class ProtoFeatureLightOracle {
    static PalettedContainerFactory factory;
    static sun.misc.Unsafe unsafe;

    static class RecordingLight extends LevelLightEngine {
        int checks;
        int sections;
        RecordingLight() { super(null, false, false); }
        @Override public void checkBlock(BlockPos pos) { checks++; }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) { sections++; }
    }

    static String probe(String stage, ChunkStatus status, String name, BlockState before, BlockState after)
            throws InstantiationException {
        var chunk = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        var position = new BlockPos(1, 7, 1);
        chunk.setBlockState(position, before, 2);
        var light = (RecordingLight) unsafe.allocateInstance(RecordingLight.class);
        chunk.setLightEngine(light);
        chunk.setPersistedStatus(status);
        var old = chunk.setBlockState(position, after, 2);
        if (old != before || chunk.getBlockState(position) != after) {
            throw new AssertionError("block transition differs");
        }
        return stage + " " + name + " " + light.checks + " " + light.sections;
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var lookup = VanillaRegistries.createWorldLookup();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var biome = lookup.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);

        var sulfur = Blocks.SULFUR.defaultBlockState();
        var water = Blocks.WATER.defaultBlockState();
        var stone = Blocks.STONE.defaultBlockState();
        var air = Blocks.AIR.defaultBlockState();
        var lines = new ArrayList<String>();
        var statuses = List.of(ChunkStatus.TERRAIN, ChunkStatus.FEATURES, ChunkStatus.INITIALIZE_LIGHT);
        var names = List.of("terrain", "features", "initialize_light");
        for (int i = 0; i < statuses.size(); i++) {
            var status = statuses.get(i);
            var name = names.get(i);
            lines.add(probe(name, status, "sulfur_water", sulfur, water));
            lines.add(probe(name, status, "stone_water", stone, water));
            lines.add(probe(name, status, "sulfur_stone", sulfur, stone));
            lines.add(probe(name, status, "air_stone", air, stone));
        }
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
