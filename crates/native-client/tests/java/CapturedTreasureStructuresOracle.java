import com.mojang.serialization.Codec;
import com.mojang.serialization.Lifecycle;
import it.unimi.dsi.fastutil.longs.LongSet;
import java.nio.file.Path;
import java.util.List;
import java.util.Map;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.*;
import net.minecraft.resources.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.storage.SerializableChunkData;
import net.minecraft.world.level.levelgen.structure.*;
import net.minecraft.world.level.levelgen.structure.pieces.*;

/** Check a disposable captured FULL draft with Java's 26.3 serializers. */
public class CapturedTreasureStructuresOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var chunk = NbtIo.read(Path.of(args[0]));
        int x = Integer.parseInt(args[1]);
        int z = Integer.parseInt(args[2]);
        int bx = Integer.parseInt(args[3]);
        int by = Integer.parseInt(args[4]);
        int bz = Integer.parseInt(args[5]);
        var position = new ChunkPos(x, z);
        if (chunk.getIntOr("DataVersion", 0) != 5023) throw new AssertionError("data version differs");

        var lookup = VanillaRegistries.createWorldLookup().lookupOrThrow(Registries.STRUCTURE);
        var vanillaId = Identifier.parse("minecraft:buried_treasure");
        var structure = lookup.getOrThrow(ResourceKey.create(Registries.STRUCTURE, vanillaId)).value();
        var registry = new MappedRegistry<Structure>(Registries.STRUCTURE, Lifecycle.stable());
        Registry.register(registry, Identifier.parse("example:treasure"), structure);
        registry.freeze();
        var access = new RegistryAccess.ImmutableRegistryAccess(List.of(registry));
        var context = new StructurePieceSerializationContext(null, access, null);
        var unpackStarts = SerializableChunkData.class.getDeclaredMethod(
                "unpackStructureStart", StructurePieceSerializationContext.class, CompoundTag.class, long.class);
        var unpackReferences = SerializableChunkData.class.getDeclaredMethod(
                "unpackStructureReferences", RegistryAccess.class, ChunkPos.class, CompoundTag.class);
        var pack = SerializableChunkData.class.getDeclaredMethod(
                "packStructureData", StructurePieceSerializationContext.class, ChunkPos.class, Map.class, Map.class);
        unpackStarts.setAccessible(true);
        unpackReferences.setAccessible(true);
        pack.setAccessible(true);
        var structures = chunk.getCompoundOrEmpty("structures");
        var starts = (Map<?, ?>) unpackStarts.invoke(null, context, structures, 42L);
        var references = (Map<?, ?>) unpackReferences.invoke(null, access, position, structures);
        var start = (StructureStart) starts.get(structure);
        var referenceSet = (LongSet) references.get(structure);
        if (start == null || !start.getChunkPos().equals(position) || start.getPieces().size() != 1)
            throw new AssertionError("treasure start was lost");
        if (referenceSet == null || !referenceSet.contains(ChunkPos.pack(x, z)))
            throw new AssertionError("treasure reference was lost");
        var box = start.getPieces().get(0).getBoundingBox();
        if (box.minX() != bx || box.maxX() != bx || box.minY() != by || box.maxY() != by
                || box.minZ() != bz || box.maxZ() != bz)
            throw new AssertionError("treasure bounds differ");
        var repacked = (CompoundTag) pack.invoke(null, context, position, starts, references);
        var restored = (Map<?, ?>) unpackStarts.invoke(null, context, repacked, 42L);
        var restoredStart = (StructureStart) restored.get(structure);
        if (restoredStart == null || !restoredStart.getPieces().get(0).getBoundingBox().equals(box))
            throw new AssertionError("treasure changed in Java round trip");

        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var biome = Holder.direct((Biome) ((sun.misc.Unsafe) unsafeField.get(null)).allocateInstance(Biome.class));
        var biomeIds = new IdMapper<Holder<Biome>>();
        biomeIds.add(biome);
        var blocks = Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY);
        var biomes = Strategy.createForBiomes(biomeIds);
        Codec<Holder<Biome>> biomeCodec = Codec.STRING.xmap(name -> {
            if (!name.equals("example:isolated")) throw new IllegalArgumentException(name);
            return biome;
        }, value -> "example:isolated");
        var factory = new PalettedContainerFactory(blocks, Blocks.AIR.defaultBlockState(),
                PalettedContainer.codecRW(BlockState.CODEC, blocks, Blocks.AIR.defaultBlockState()),
                biomes, biome, PalettedContainer.codecRO(biomeCodec, biomes, biome));
        var height = LevelHeightAccessor.create(-64, 384);
        var parsed = SerializableChunkData.parse(height, factory, chunk);
        if (parsed == null) throw new AssertionError("FULL chunk was not parsed");
        var output = parsed.write();
        if (!structures.equals(output.getCompoundOrEmpty("structures")))
            throw new AssertionError("chunk serialization changed structure data");
        NbtIo.write(output, Path.of(args[6]));
    }
}
