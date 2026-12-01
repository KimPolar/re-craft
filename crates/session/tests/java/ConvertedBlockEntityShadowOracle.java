import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.WorldGenRegion;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;

/** Exercise overlapping pending and live entities on a real LevelChunk. */
public class ConvertedBlockEntityShadowOracle {
    static PalettedContainerFactory factory;

    static class FakeLevel extends ServerLevel {
        FakeLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public PalettedContainerFactory palettedContainerFactory() { return factory; }
        @Override public RegistryAccess registryAccess() {
            return RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        }
    }

    static class FakeRegion extends WorldGenRegion {
        LevelChunk chunk;
        FakeRegion() { super(null, null, null, null); }
        @Override public boolean ensureCanWrite(BlockPos pos) { return true; }
        @Override public ChunkAccess getChunk(int x, int z) { return chunk; }
        @Override public ChunkAccess getChunk(int x, int z, ChunkStatus status, boolean create) {
            return chunk;
        }
    }

    @SuppressWarnings("unchecked")
    static Map<BlockPos, CompoundTag> pending(LevelChunk chunk) throws Exception {
        var field = ChunkAccess.class.getDeclaredField("pendingBlockEntities");
        field.setAccessible(true);
        return (Map<BlockPos, CompoundTag>) field.get(chunk);
    }

    static String positions(Collection<BlockPos> positions) {
        return String.join(",", positions.stream()
            .map(pos -> Integer.toString(pos.getX() + pos.getZ() * 16)).toList());
    }

    static String save(LevelChunk chunk, HolderLookup.Provider lookup) throws Exception {
        var positions = new ArrayList<>(chunk.getBlockEntitiesPos());
        for (var pos : positions) {
            var data = chunk.getBlockEntityNbtForSaving(pos, lookup);
            if (!StringTag.valueOf("minecraft:chest").equals(data.get("id"))
                || !ByteTag.valueOf((byte) 0).equals(data.get("keepPacked"))) {
                throw new AssertionError("unexpected saved chest: " + data);
            }
        }
        return positions(positions);
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var lookup = VanillaRegistries.createWorldLookup();
        var biome = lookup.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var level = (FakeLevel) unsafe.allocateInstance(FakeLevel.class);
        var proto = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        for (int i = 0; i < 24; i++) {
            var pos = new BlockPos(i % 16, 8, i / 16);
            proto.getSection(0).setBlockState(pos.getX(), pos.getY(), pos.getZ(),
                Blocks.CHEST.defaultBlockState(), false);
            var dummy = new CompoundTag();
            dummy.putString("id", "DUMMY");
            dummy.putInt("x", pos.getX());
            dummy.putInt("y", pos.getY());
            dummy.putInt("z", pos.getZ());
            proto.setBlockEntityNbt(dummy);
        }
        var full = new LevelChunk(level, proto, null);
        var region = (FakeRegion) unsafe.allocateInstance(FakeRegion.class);
        region.chunk = full;
        var levelField = WorldGenRegion.class.getDeclaredField("level");
        unsafe.putObject(region, unsafe.objectFieldOffset(levelField), level);
        for (int i = 0; i < 24; i += 2) {
            var pos = new BlockPos(i % 16, 8, i / 16);
            if (!region.setBlock(pos, Blocks.CHEST.defaultBlockState(), 18))
                throw new AssertionError("chest write rejected");
        }
        var firstPos = new BlockPos(0, 8, 0);
        var first = full.getBlockEntity(firstPos);
        region.setBlock(firstPos, Blocks.CHEST.defaultBlockState(), 18);
        boolean replaced = first != full.getBlockEntity(firstPos);
        out.println("BEGIN_RESULT");
        out.println("replaced " + replaced);
        out.println("pending_before " + positions(pending(full).keySet()));
        out.println("save " + save(full, lookup));
        out.println("pending_after_save " + positions(pending(full).keySet()));
        full.postProcessGeneration(level);
        out.println("pending_after_post " + positions(pending(full).keySet()));
        out.println("post_save " + save(full, lookup));
        for (var pos : List.of(new BlockPos(0, 8, 2), new BlockPos(11, 0, 0),
                               new BlockPos(9, 8, 1), new BlockPos(11, 8, 1),
                               new BlockPos(14, 8, 1), new BlockPos(15, 8, 1))) {
            var dummy = new CompoundTag();
            dummy.putString("id", "DUMMY");
            dummy.putInt("x", pos.getX());
            dummy.putInt("y", pos.getY());
            dummy.putInt("z", pos.getZ());
            full.setBlockEntityNbt(dummy);
        }
        out.println("pending_reinsert " + positions(pending(full).keySet()));
        out.println("END_RESULT");
    }
}
