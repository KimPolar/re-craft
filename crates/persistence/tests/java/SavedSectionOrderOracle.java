import com.mojang.serialization.Codec;
import java.nio.file.Path;
import java.util.StringJoiner;
import net.minecraft.SharedConstants;
import net.minecraft.core.Holder;
import net.minecraft.core.IdMapper;
import net.minecraft.nbt.NbtIo;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.PalettedContainer;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.Strategy;
import net.minecraft.world.level.chunk.storage.SerializableChunkData;

// Parse the supplied chunk with Java 26.3, then report the section data in the
// order used by SerializableChunkData.read for retain and light queue calls.
public class SavedSectionOrderOracle {
    static final java.io.PrintStream OUT = System.out;

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var biome = Holder.direct((Biome) ((sun.misc.Unsafe) unsafeField.get(null))
            .allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        var blocks = Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY);
        var biomes = Strategy.createForBiomes(ids);
        Codec<Holder<Biome>> biomeCodec = Codec.STRING.xmap(name -> biome, value -> "example:test");
        var factory = new PalettedContainerFactory(
            blocks, Blocks.AIR.defaultBlockState(),
            PalettedContainer.codecRW(BlockState.CODEC, blocks, Blocks.AIR.defaultBlockState()),
            biomes, biome, PalettedContainer.codecRO(biomeCodec, biomes, biome));

        for (int i = 0; i < args.length; i++) {
            var chunk = NbtIo.read(Path.of(args[i]));
            var parsed = SerializableChunkData.parse(LevelHeightAccessor.create(0, 32), factory, chunk);
            if (parsed == null) throw new AssertionError("chunk did not parse");
            for (boolean sky : new boolean[] { false, true }) {
                var events = new StringJoiner(",");
                boolean retained = false;
                for (var section : parsed.sectionData()) {
                    var block = section.blockLight();
                    var skyLight = sky ? section.skyLight() : null;
                    if (block == null && skyLight == null) continue;
                    if (!retained) {
                        events.add("R");
                        retained = true;
                    }
                    if (block != null) {
                        events.add("B:" + section.y() + ":" + (block.getData()[0] & 255));
                    }
                    if (skyLight != null) {
                        events.add("S:" + section.y() + ":" + (skyLight.getData()[0] & 255));
                    }
                }
                OUT.println("TRACE|" + i + "|" + sky + "|" + events);
            }
        }
    }
}
