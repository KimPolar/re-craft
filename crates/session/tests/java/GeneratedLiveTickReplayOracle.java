import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Proxy;
import java.util.List;
import net.minecraft.core.BlockPos;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelAccessor;
import net.minecraft.world.ticks.LevelChunkTicks;
import net.minecraft.world.ticks.LevelTicks;
import net.minecraft.world.ticks.ProtoChunkTicks;
import net.minecraft.world.ticks.ScheduledTick;
import net.minecraft.world.ticks.SavedTick;
import net.minecraft.world.ticks.TickPriority;

public class GeneratedLiveTickReplayOracle {
    static void saved(String label, LevelChunkTicks<String> ticks) {
        System.out.print(label);
        for (var tick : ticks.pack(220)) {
            var p = tick.pos();
            System.out.print(" " + tick.type() + "/" + p.getX() + "," + p.getY() + "," + p.getZ()
                + "/" + tick.delay() + "/" + tick.priority().getValue());
        }
        System.out.println();
    }

    public static void main(String[] args) {
        long[] counter = {700};
        var level = (LevelAccessor)Proxy.newProxyInstance(LevelAccessor.class.getClassLoader(),
            new Class[]{LevelAccessor.class}, (proxy, method, arguments) -> switch (method.getName()) {
                case "getGameTime" -> 220L;
                case "nextSubTickCount" -> counter[0]++;
                default -> InvocationHandler.invokeDefault(proxy, method, arguments);
            });
        var blocks = new LevelTicks<String>(p -> true);
        var fluids = new LevelTicks<String>(p -> true);
        var secondBlocks = new LevelChunkTicks<String>(List.of());
        var secondFluids = new LevelChunkTicks<String>(List.of());
        var firstBlocks = new LevelChunkTicks<String>(List.of(
            new SavedTick<>("minecraft:sand", new BlockPos(1, 4, 1), 3, TickPriority.NORMAL)));
        var firstFluids = new LevelChunkTicks<String>(List.of());
        var first = new ChunkPos(0, 0);
        var second = new ChunkPos(1, 0);
        blocks.addContainer(second, secondBlocks);
        fluids.addContainer(second, secondFluids);
        blocks.addContainer(first, firstBlocks);
        fluids.addContainer(first, firstFluids);

        // Generation keeps the original proto tick and appends a new one.
        var proto = ProtoChunkTicks.load(List.of(
            new SavedTick<>("minecraft:sand", new BlockPos(1, 4, 1), 3, TickPriority.NORMAL)));
        proto.schedule(new ScheduledTick<>("minecraft:gravel", new BlockPos(4, 4, 1), 999, TickPriority.HIGH, 0));
        firstBlocks = new LevelChunkTicks<String>(proto.scheduledTicks());
        firstFluids = new LevelChunkTicks<String>(List.of());
        blocks.addContainer(first, firstBlocks);
        fluids.addContainer(first, firstFluids);
        blocks.schedule(level.createTick(new BlockPos(1, 4, 1), "minecraft:sand", 4, TickPriority.NORMAL));
        fluids.schedule(level.createTick(new BlockPos(2, 4, 1), "minecraft:water", 3, TickPriority.NORMAL));
        blocks.schedule(level.createTick(new BlockPos(3, 4, 1), "minecraft:stone", 2, TickPriority.NORMAL));

        secondBlocks = new LevelChunkTicks<String>(List.of());
        secondFluids = new LevelChunkTicks<String>(List.of());
        blocks.addContainer(second, secondBlocks);
        fluids.addContainer(second, secondFluids);
        blocks.schedule(level.createTick(new BlockPos(17, 4, 1), "minecraft:gravel", 4, TickPriority.NORMAL));
        fluids.schedule(level.createTick(new BlockPos(18, 4, 1), "minecraft:water", 1, TickPriority.NORMAL));
        firstBlocks.unpack(220);
        firstFluids.unpack(220);
        secondBlocks.unpack(220);
        secondFluids.unpack(220);
        System.out.println("BEGIN_RESULT");
        System.out.println("counter " + counter[0]);
        saved("B0", firstBlocks);
        saved("B1", secondBlocks);
        saved("F0", firstFluids);
        saved("F1", secondFluids);
        blocks.tick(230, 100, (p, type) -> System.out.println("B " + type + "/" + p.getX() + "," + p.getY() + "," + p.getZ()));
        fluids.tick(230, 100, (p, type) -> System.out.println("F " + type + "/" + p.getX() + "," + p.getY() + "," + p.getZ()));
        System.out.println("END_RESULT");
    }
}
