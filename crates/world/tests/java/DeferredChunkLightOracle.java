import com.mojang.serialization.Codec;
import java.util.concurrent.CompletableFuture;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.IdMapper;
import net.minecraft.core.SectionPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ThreadedLevelLightEngine;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LightChunk;
import net.minecraft.world.level.chunk.PalettedContainer;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.Strategy;
import net.minecraft.world.level.chunk.UpgradeData;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.chunk.status.ChunkStatusTasks;
import sun.misc.Unsafe;

// Run the actual 26.3 lightChunk pre/post lambdas with an actual chunk flag.
public class DeferredChunkLightOracle extends ThreadedLiveLightOracle {
    ProtoChunk proto;
    static Object result(java.lang.reflect.Method method, Object receiver, Object... arguments) {
        try { return method.invoke(receiver, arguments); }
        catch (ReflectiveOperationException error) { throw new RuntimeException(error); }
    }
    public LightChunk getChunkForLighting(int x, int z) {
        return x == 0 && z == 0 ? proto : super.getChunkForLighting(x, z);
    }

    public static void main(String[] args) throws Exception {
        QueuedSectionLightOracle.OUT.flush();
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var options = java.util.Arrays.asList(args);
        boolean sky = !options.contains("no-sky"), initiallyLit = !options.contains("unlit");
        boolean postFirst = options.contains("post-first");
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
        var world = new DeferredChunkLightOracle();
        for (int x = -3; x <= 3; x++) for (int z = -3; z <= 3; z++) {
            var position = new ChunkPos(x, z);
            var chunk = world.new TestChunk(x, z);
            world.chunks.put(position, chunk);
            world.put(new BlockPos(x * 16, 1, z * 16), Blocks.STONE.defaultBlockState());
        }
        var position = new ChunkPos(0, 0);
        var torch = new BlockPos(8, 20, 8);
        world.put(torch, Blocks.TORCH.defaultBlockState());
        world.proto = new ProtoChunk(position, UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 32), factory, null);
        world.proto.getSection(0).setBlockState(0, 1, 0, Blocks.STONE.defaultBlockState());
        world.proto.getSection(1).setBlockState(8, 4, 8, Blocks.TORCH.defaultBlockState());
        world.proto.setPersistedStatus(ChunkStatus.FULL);
        world.proto.setLightCorrect(initiallyLit);
        world.proto.initializeLightSources();
        var engine = new ThreadedLevelLightEngine(world, null, sky, null, null);
        var taskType = Class.forName("net.minecraft.server.level.ThreadedLevelLightEngine$TaskType");
        Object pre = taskType.getEnumConstants()[0], post = taskType.getEnumConstants()[1];
        var add = method("lambda$addTask$0", taskType, Runnable.class);
        var update = method("runUpdate");
        var section = method("lambda$updateSectionStatus$1", SectionPos.class, boolean.class);
        var initialize = method("lambda$initializeLight$2", ChunkPos.class, boolean.class, ChunkAccess.class);
        var preLight = method("lambda$lightChunk$0", boolean.class, ChunkPos.class);
        var postLight = method("lambda$lightChunk$2", ChunkAccess.class);
        var isLighted = ChunkStatusTasks.class.getDeclaredMethod("isLighted", ChunkAccess.class);
        isLighted.setAccessible(true);
        for (int x = -2; x <= 2; x++) for (int z = -2; z <= 2; z++) {
            var sectionPos = SectionPos.of(x, 0, z);
            call(add, engine, pre, (Runnable)() -> call(section, engine, sectionPos, false));
        }
        call(add, engine, pre, (Runnable)() -> call(section, engine, SectionPos.of(0, 1, 0), false));
        call(add, engine, post, (Runnable)() -> call(initialize, engine, position, initiallyLit, world.proto));
        call(update, engine);
        call(update, engine);
        capture(engine, sky, "initial");

        boolean captured = (boolean) result(isLighted, null, world.proto);
        world.proto.setLightCorrect(false);
        if (!postFirst) call(add, engine, pre, (Runnable)() -> call(preLight, engine, captured, position));
        var future = CompletableFuture.supplyAsync(
            () -> (ChunkAccess) result(postLight, null, world.proto),
            task -> call(add, engine, post, task));
        QueuedSectionLightOracle.OUT.printf("S|start|%b|%b|%b%n", captured, world.proto.isLightCorrect(), future.isDone());
        call(update, engine);
        QueuedSectionLightOracle.OUT.printf("S|post|%b|%b%n", world.proto.isLightCorrect(), future.isDone());
        capture(engine, sky, "post");
        if (future.join() != world.proto) throw new AssertionError("different chunk");
        if (postFirst) {
            call(add, engine, pre, (Runnable)() -> call(preLight, engine, captured, position));
            call(update, engine);
            QueuedSectionLightOracle.OUT.printf("S|pre|%b|%b%n", world.proto.isLightCorrect(), future.isDone());
            capture(engine, sky, "late-pre");
        }
    }
}
