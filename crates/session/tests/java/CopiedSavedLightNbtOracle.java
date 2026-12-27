import com.mojang.serialization.Codec;
import java.nio.file.Path;
import java.util.HexFormat;
import java.util.TreeMap;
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
import net.minecraft.world.level.chunk.DataLayer;
import net.minecraft.world.level.chunk.PalettedContainer;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.Strategy;
import net.minecraft.world.level.chunk.storage.SerializableChunkData;
import sun.misc.Unsafe;

// Round-trip a copied saved chunk through the installed 26.3 serializer.
public class CopiedSavedLightNbtOracle {
    static String bytes(DataLayer layer) {
        return layer == null ? "-" : HexFormat.of().formatHex(layer.getData());
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        var unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (Unsafe) unsafeField.get(null);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var biomeIds = new IdMapper<Holder<Biome>>();
        biomeIds.add(biome);
        var blocks = Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY);
        var biomes = Strategy.createForBiomes(biomeIds);
        Codec<Holder<Biome>> biomeCodec = Codec.STRING.xmap(name -> biome, value -> "test:biome");
        var factory = new PalettedContainerFactory(blocks, Blocks.AIR.defaultBlockState(),
            PalettedContainer.codecRW(BlockState.CODEC, blocks, Blocks.AIR.defaultBlockState()),
            biomes, biome, PalettedContainer.codecRO(biomeCodec, biomes, biome));
        var height = LevelHeightAccessor.create(-64, 384);
        var parsed = SerializableChunkData.parse(height, factory, NbtIo.read(Path.of(args[0])));
        if (parsed == null || !parsed.lightCorrect()) throw new AssertionError("chunk light incomplete");
        var reread = SerializableChunkData.parse(height, factory, parsed.write());
        if (reread == null || !reread.lightCorrect()) throw new AssertionError("round-trip light incomplete");
        var rows = new TreeMap<Integer, String>();
        for (var section : reread.sectionData()) {
            if (section.blockLight() == null && section.skyLight() == null) continue;
            var row = "Y|" + section.y() + "|" + bytes(section.blockLight()) + "|" + bytes(section.skyLight());
            if (rows.put(section.y(), row) != null) throw new AssertionError("duplicate section");
        }
        System.out.println("BEGIN_RESULT");
        rows.values().forEach(System.out::println);
        System.out.println("END_RESULT");
    }
}
