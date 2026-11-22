import com.mojang.serialization.Codec;
import java.io.DataInput;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Objects;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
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
import net.minecraft.world.level.chunk.status.ChunkStatus;

/** Read and rewrite a disposable resumed light draft with Java 26.3. */
public class ResumedLightOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var lookup = VanillaRegistries.createWorldLookup().lookupOrThrow(Registries.BIOME);
        Holder<Biome> defaultBiome = lookup.getOrThrow(ResourceKey.create(Registries.BIOME, Identifier.parse("minecraft:plains")));
        var ids = new IdMapper<Holder<Biome>>();
        lookup.listElements().forEach(ids::add);
        var blockStrategy = Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY);
        var biomeStrategy = Strategy.createForBiomes(ids);
        Codec<Holder<Biome>> biomeCodec = Codec.STRING.xmap(
            name -> lookup.getOrThrow(ResourceKey.create(Registries.BIOME, Identifier.parse(name))),
            biome -> biome.unwrapKey().orElseThrow().identifier().toString());
        var blocksCodec = PalettedContainer.codecRW(BlockState.CODEC, blockStrategy, Blocks.AIR.defaultBlockState());
        var biomesCodec = PalettedContainer.codecRO(biomeCodec, biomeStrategy, defaultBiome);
        var factory = new PalettedContainerFactory(blockStrategy, Blocks.AIR.defaultBlockState(),
            blocksCodec, biomeStrategy, defaultBiome, biomesCodec);
        CompoundTag original;
        try (var input = new java.io.DataInputStream(Files.newInputStream(Path.of(args[0])))) {
            original = NbtIo.read((DataInput) input);
        }
        boolean spawnStatus = args.length > 3 && args[3].equals("status:spawn");
        boolean fullStatus = args.length > 3 && args[3].equals("status:full");
        if (!spawnStatus && !fullStatus) original.putString("Status", "minecraft:light");
        var height = LevelHeightAccessor.create(Integer.parseInt(args[1]), Integer.parseInt(args[2]));
        var parsed = SerializableChunkData.parse(height, factory, original);
        if (parsed == null || parsed.chunkStatus() != (fullStatus ? ChunkStatus.FULL : spawnStatus ? ChunkStatus.SPAWN : ChunkStatus.LIGHT)) throw new AssertionError("status");
        var rewritten = parsed.write();
        if (fullStatus && args.length > 4 && args[4].equals("block")) {
            if (args.length != 9) throw new AssertionError("block arguments");
            int x = Integer.parseInt(args[5]), y = Integer.parseInt(args[6]), z = Integer.parseInt(args[7]);
            if (Math.floorDiv(x, 16) != original.getIntOr("xPos", Integer.MAX_VALUE)
                    || Math.floorDiv(z, 16) != original.getIntOr("zPos", Integer.MAX_VALUE))
                throw new AssertionError("block is outside the chunk");
            var reparsed = SerializableChunkData.parse(height, factory, rewritten);
            if (reparsed == null) throw new AssertionError("rewritten chunk missing");
            var before = parsed.sectionData().stream()
                    .filter(section -> section.y() == Math.floorDiv(y, 16)).findFirst().orElseThrow();
            var after = reparsed.sectionData().stream()
                    .filter(section -> section.y() == Math.floorDiv(y, 16)).findFirst().orElseThrow();
            if (before.chunkSection() == null || after.chunkSection() == null)
                throw new AssertionError("block section missing");
            var block = before.chunkSection().getBlockState(Math.floorMod(x, 16), Math.floorMod(y, 16), Math.floorMod(z, 16));
            var saved = after.chunkSection().getBlockState(Math.floorMod(x, 16), Math.floorMod(y, 16), Math.floorMod(z, 16));
            if (!BuiltInRegistries.BLOCK.getKey(block.getBlock()).toString().equals(args[8]) || block != saved)
                throw new AssertionError("saved block changed: " + block + " != " + saved);
        } else if (fullStatus && args.length > 4) {
            CompoundTag entityChunk;
            try (var input = new java.io.DataInputStream(Files.newInputStream(Path.of(args[4])))) {
                entityChunk = NbtIo.read((DataInput) input);
            }
            int[] position = entityChunk.getIntArray("Position").orElseThrow();
            if (position.length != 2 || position[0] != original.getIntOr("xPos", Integer.MAX_VALUE)
                    || position[1] != original.getIntOr("zPos", Integer.MAX_VALUE)) throw new AssertionError("entity position");
            if (entityChunk.getIntOr("DataVersion", 0) != 5023) throw new AssertionError("entity data version");
            var entities = entityChunk.getListOrEmpty("Entities");
            if (entities.isEmpty() || !entities.getCompoundOrEmpty(0).getStringOr("id", "").equals("minecraft:pig")) throw new AssertionError("pig entity missing");
        }
        if (args.length > 3 && args[3].startsWith("entities:")) {
            String expectedEntity = "minecraft:" + args[3].substring("entities:".length());
            if (!Objects.equals(original.get("entities"), rewritten.get("entities"))) throw new AssertionError("spawned entities changed");
            var entities = original.getListOrEmpty("entities");
            if (entities.isEmpty()) throw new AssertionError("spawned entities missing");
            for (int i = 0; i < entities.size(); i++) {
                var entity = entities.getCompoundOrEmpty(i);
                if (!entity.getStringOr("id", "").equals(expectedEntity)) throw new AssertionError("wrong entity");
            }
        }
        var source = original.getListOrEmpty("sections");
        var output = rewritten.getListOrEmpty("sections");
        int checked = 0;
        for (int i = 0; i < source.size(); i++) {
            var before = source.getCompoundOrEmpty(i);
            byte y = before.getByteOr("Y", (byte) 127);
            CompoundTag after = null;
            for (int j = 0; j < output.size(); j++) {
                var candidate = output.getCompoundOrEmpty(j);
                if (candidate.getByteOr("Y", (byte) 127) == y) { after = candidate; break; }
            }
            if (after == null) throw new AssertionError("section missing: " + y);
            for (var key : new String[]{"BlockLight", "SkyLight"}) {
                if (!Objects.equals(before.get(key), after.get(key))) throw new AssertionError(key + " changed at " + y);
                if (before.get(key) != null) checked++;
            }
        }
        if (checked == 0) throw new AssertionError("no light layers checked");
    }
}
