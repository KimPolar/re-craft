import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.IdMapper;
import net.minecraft.core.SectionPos;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.BlockGetter;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.biome.Biomes;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.LightChunk;
import net.minecraft.world.level.chunk.LightChunkGetter;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.Strategy;
import net.minecraft.world.level.chunk.UpgradeData;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.lighting.LevelLightEngine;

public class ProtoLightStatusOracle {
    private static final class SpyLight extends LevelLightEngine {
        int sections;
        int checks;

        SpyLight() {
            super(new LightChunkGetter() {
                @Override public LightChunk getChunkForLighting(int x, int z) { return null; }
                @Override public BlockGetter getLevel() { return null; }
            }, false, false);
        }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) { sections++; }
        @Override public void checkBlock(BlockPos pos) { checks++; }
    }

    public static void main(String[] args) {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var registries = VanillaRegistries.createWorldLookup();
        var biome = registries.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
        var ids = new IdMapper<Holder<net.minecraft.world.level.biome.Biome>>();
        ids.add(biome);
        var palette = new PalettedContainerFactory(
                Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
                Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        for (var status : new ChunkStatus[] {
                ChunkStatus.TERRAIN, ChunkStatus.FEATURES,
                ChunkStatus.INITIALIZE_LIGHT, ChunkStatus.LIGHT }) {
            var chunk = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
                    LevelHeightAccessor.create(0, 16), palette, null);
            var light = new SpyLight();
            chunk.setLightEngine(light);
            chunk.setPersistedStatus(status);
            var position = new BlockPos(1, 5, 1);
            chunk.setBlockState(position, Blocks.STONE.defaultBlockState(), 3);
            chunk.setBlockState(position, Blocks.AIR.defaultBlockState(), 3);
            System.out.printf("PROTO %s %d %d%n", status, light.sections, light.checks);
        }
    }
}
