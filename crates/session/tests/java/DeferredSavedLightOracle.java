import com.mojang.serialization.Codec;
import java.lang.reflect.Method;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.StringJoiner;
import java.util.concurrent.CompletableFuture;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.IdMapper;
import net.minecraft.core.SectionPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ThreadedLevelLightEngine;
import net.minecraft.nbt.NbtIo;
import net.minecraft.world.level.BlockGetter;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.DataLayer;
import net.minecraft.world.level.chunk.LightChunk;
import net.minecraft.world.level.chunk.LightChunkGetter;
import net.minecraft.world.level.chunk.PalettedContainer;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.Strategy;
import net.minecraft.world.level.chunk.UpgradeData;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.chunk.status.ChunkStatusTasks;
import net.minecraft.world.level.chunk.storage.SerializableChunkData;
import net.minecraft.world.level.material.FluidState;
import sun.misc.Unsafe;

public class DeferredSavedLightOracle implements LightChunkGetter, BlockGetter {
    ProtoChunk chunk;

    public int getMinY() { return 0; }
    public int getHeight() { return 32; }
    public BlockGetter getLevel() { return this; }
    public LightChunk getChunkForLighting(int x, int z) {
        return x == 0 && z == 0 ? chunk : null;
    }
    public void onLightUpdate(LightLayer layer, SectionPos position) {}
    public BlockEntity getBlockEntity(BlockPos position) { return null; }
    public BlockState getBlockState(BlockPos position) {
        return position.getX() >= 0 && position.getX() < 16
                && position.getZ() >= 0 && position.getZ() < 16
                && position.getY() >= 0 && position.getY() < 32
            ? chunk.getBlockState(position) : Blocks.AIR.defaultBlockState();
    }
    public FluidState getFluidState(BlockPos position) { return getBlockState(position).getFluidState(); }

    static Method method(Class<?> owner, String name, Class<?>... arguments) throws Exception {
        var method = owner.getDeclaredMethod(name, arguments);
        method.setAccessible(true);
        return method;
    }
    static Object call(Method method, Object receiver, Object... arguments) {
        try { return method.invoke(receiver, arguments); }
        catch (ReflectiveOperationException error) { throw new RuntimeException(error); }
    }

    static int layer(ThreadedLevelLightEngine engine, LightLayer channel, int y) {
        var data = engine.getLayerListener(channel).getDataLayerData(SectionPos.of(0, y, 0));
        return data == null ? -1 : data.getData()[0] & 255;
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
        boolean lightStage = args.length != 0 && args[0].equals("--light-stage");
        boolean postFirst = lightStage && args.length > 1 && args[1].equals("post-first");
        if (args.length != 0 && !lightStage) {
            var height = LevelHeightAccessor.create(-64, 384);
            var parsed = SerializableChunkData.parse(height, factory, NbtIo.read(Path.of(args[0])));
            if (parsed == null) throw new AssertionError("saved chunk did not parse");
            var chunk = new ProtoChunk(parsed.chunkPos(), UpgradeData.EMPTY, height, factory, null);
            for (var section : parsed.sectionData()) {
                int index = section.y() - height.getMinSectionY();
                if (section.chunkSection() != null && index >= 0 && index < chunk.getSections().length)
                    chunk.getSections()[index] = section.chunkSection();
            }
            chunk.initializeLightSources();
            var heights = new StringJoiner(",");
            for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                heights.add(Integer.toString(chunk.getSkyLightSources().getLowestSourceY(x, z)));
            var sections = new StringJoiner(",");
            for (int i = 0; i < chunk.getSections().length; i++)
                if (!chunk.getSections()[i].hasOnlyAir()) sections.add(Integer.toString(i + height.getMinSectionY()));
            System.out.println("BEGIN_RESULT");
            System.out.println("H|" + heights);
            System.out.println("S|" + sections);
            System.out.println("END_RESULT");
            return;
        }
        var taskType = Class.forName("net.minecraft.server.level.ThreadedLevelLightEngine$TaskType");
        var pre = taskType.getEnumConstants()[0];
        var post = taskType.getEnumConstants()[1];
        var add = method(ThreadedLevelLightEngine.class, "lambda$addTask$0", taskType, Runnable.class);
        var update = method(ThreadedLevelLightEngine.class, "runUpdate");
        var retain = method(ThreadedLevelLightEngine.class, "lambda$retainData$1", ChunkPos.class, boolean.class);
        var saved = method(ThreadedLevelLightEngine.class, "lambda$queueSectionData$1", LightLayer.class, SectionPos.class, DataLayer.class);
        var initializePre = method(ThreadedLevelLightEngine.class, "lambda$initializeLight$0", ChunkAccess.class, ChunkPos.class);
        var initializePost = method(ThreadedLevelLightEngine.class, "lambda$initializeLight$2", ChunkPos.class, boolean.class, ChunkAccess.class);
        var isLighted = method(ChunkStatusTasks.class, "isLighted", ChunkAccess.class);
        var lightPre = method(ThreadedLevelLightEngine.class, "lambda$lightChunk$0", boolean.class, ChunkPos.class);
        var lightPost = method(ThreadedLevelLightEngine.class, "lambda$lightChunk$2", ChunkAccess.class);
        System.out.println("BEGIN_RESULT");
        for (boolean hasSky : new boolean[]{false, true}) {
            for (boolean lightCorrect : new boolean[]{false, true}) {
                if (lightStage && hasSky && !lightCorrect) continue;
                var world = new DeferredSavedLightOracle();
                var position = new ChunkPos(0, 0);
                world.chunk = new ProtoChunk(position, UpgradeData.EMPTY,
                    LevelHeightAccessor.create(0, 32), factory, null);
                var section = world.chunk.getSection(0);
                for (int y = 0; y < 16; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                    section.setBlockState(x, y, z, Blocks.STONE.defaultBlockState());
                world.chunk.setPersistedStatus(ChunkStatus.FULL);
                world.chunk.setLightCorrect(lightCorrect);
                world.chunk.initializeLightSources();
                var engine = new ThreadedLevelLightEngine(world, null, hasSky, null, null);
                call(add, engine, pre, (Runnable) () -> call(retain, engine, position, true));
                for (int y = 0; y < 2; y++) {
                    var sectionPos = SectionPos.of(0, y, 0);
                    var blockBytes = new byte[2048];
                    Arrays.fill(blockBytes, (byte) 0x33);
                    call(add, engine, pre, (Runnable) () -> call(saved, engine, LightLayer.BLOCK, sectionPos, new DataLayer(blockBytes)));
                    if (hasSky) {
                        var skyBytes = new byte[2048];
                        Arrays.fill(skyBytes, (byte) 0x55);
                        call(add, engine, pre, (Runnable) () -> call(saved, engine, LightLayer.SKY, sectionPos, new DataLayer(skyBytes)));
                    }
                }
                call(add, engine, pre, (Runnable) () -> call(initializePre, engine, world.chunk, position));
                boolean lighted = (boolean) call(isLighted, null, world.chunk);
                var future = CompletableFuture.supplyAsync(
                    () -> (ChunkAccess) call(initializePost, engine, position, lighted, world.chunk),
                    task -> call(add, engine, post, task));
                boolean before = future.isDone();
                call(update, engine);
                if (future.join() != world.chunk) throw new AssertionError("different chunk");
                if (lightStage) {
                    boolean captured = (boolean) call(isLighted, null, world.chunk);
                    world.chunk.setLightCorrect(false);
                    var callback = new Runnable[1];
                    var lightFuture = CompletableFuture.supplyAsync(
                        () -> (ChunkAccess) call(lightPost, null, world.chunk),
                        task -> callback[0] = task);
                    var preTask = (Runnable) () -> call(lightPre, engine, captured, position);
                    if (postFirst) call(add, engine, post, callback[0]);
                    else call(add, engine, pre, preTask);
                    boolean startCorrect = world.chunk.isLightCorrect();
                    call(update, engine);
                    boolean firstCorrect = world.chunk.isLightCorrect();
                    boolean firstDone = lightFuture.isDone();
                    if (postFirst) call(add, engine, pre, preTask);
                    else call(add, engine, post, callback[0]);
                    call(update, engine);
                    var block = engine.getLayerListener(LightLayer.BLOCK);
                    var sky = engine.getLayerListener(LightLayer.SKY);
                    System.out.printf("%b|%b|%b|%b|%b|%b|%b|%b|%d|%d|%d|%d%n",
                        hasSky, lightCorrect, postFirst, captured, startCorrect, firstCorrect,
                        firstDone, world.chunk.isLightCorrect(),
                        block.getLightValue(new BlockPos(8, 0, 8)), block.getLightValue(new BlockPos(8, 16, 8)),
                        sky.getLightValue(new BlockPos(8, 0, 8)),
                        sky.getLightValue(new BlockPos(8, 16, 8)));
                    if (!lightFuture.isDone() || lightFuture.join() != world.chunk)
                        throw new AssertionError("LIGHT did not complete the expected chunk");
                    continue;
                }
                System.out.printf("%b|%b|%b|%b|%d|%d|%d|%d|%d%n",
                    hasSky, lighted, before, future.isDone(),
                    hasSky ? world.chunk.getSkyLightSources().getHighestLowestSourceY() : 0,
                    layer(engine, LightLayer.BLOCK, 0), layer(engine, LightLayer.BLOCK, 1),
                    layer(engine, LightLayer.SKY, 0), layer(engine, LightLayer.SKY, 1));
            }
        }
        System.out.println("END_RESULT");
    }
}
