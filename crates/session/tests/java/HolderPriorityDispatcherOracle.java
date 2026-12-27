import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.concurrent.Executor;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkHolder;
import net.minecraft.server.level.ChunkLevel;
import net.minecraft.server.level.ChunkTaskDispatcher;
import net.minecraft.util.thread.TaskScheduler;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;

/** Real holders and independently stepped worldgen and light dispatchers. */
public final class HolderPriorityDispatcherOracle {
    static class Manual implements Executor {
        final ArrayDeque<Runnable> pending = new ArrayDeque<>();
        @Override public void execute(Runnable task) { pending.addLast(task); }
        boolean one() {
            var task = pending.pollFirst();
            if (task == null) return false;
            task.run();
            return true;
        }
    }

    static class Holder extends ChunkHolder {
        Holder(ChunkPos pos, int ticket, LevelChangeListener listener) {
            super(pos, ticket, LevelHeightAccessor.create(0, 256), null, listener, null);
        }
        void update() { updateFutures(null, Runnable::run); }
    }

    static void drain(Manual driver, Manual worker) {
        for (int i = 0; i < 1_000; i++) {
            boolean dispatched = driver.one();
            boolean worked = worker.one();
            if (!dispatched && !worked) return;
        }
        throw new IllegalStateException("dispatcher did not settle");
    }

    static String row(String name, List<Integer> values) {
        return name + "|" + String.join(",", values.stream().map(Object::toString).toList());
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        int unloaded = ChunkLevel.MAX_LEVEL + 1;
        var genDriver = new Manual();
        var lightDriver = new Manual();
        var genWorker = new Manual();
        var lightWorker = new Manual();
        var gen = new ChunkTaskDispatcher(TaskScheduler.wrapExecutor("gen", genWorker), genDriver);
        var light = new ChunkTaskDispatcher(TaskScheduler.wrapExecutor("light", lightWorker), lightDriver);
        ChunkHolder.LevelChangeListener listener = (pos, old, next, set) -> {
            gen.onLevelChange(pos, old, next, set);
            light.onLevelChange(pos, old, next, set);
        };
        var a = new ChunkPos(0, 0);
        var b = new ChunkPos(1, 0);
        var visible = new HashMap<ChunkPos, Holder>();
        var genResults = new ArrayList<Integer>();
        var lightResults = new ArrayList<Integer>();
        var old = new Holder(a, 37, listener);
        var other = new Holder(b, 40, listener);
        old.update();
        other.update();
        var rows = new ArrayList<String>();
        rows.add("initial|" + old.getQueueLevel() + "|" + other.getQueueLevel() + "|" + unloaded);

        gen.submit(() -> genResults.add(1), a.pack(), old::getQueueLevel);
        gen.submit(() -> genResults.add(2), b.pack(), other::getQueueLevel);
        light.submit(() -> lightResults.add(11), a.pack(), () -> {
            var holder = visible.get(a);
            return holder == null ? unloaded : Math.min(holder.getQueueLevel(), unloaded);
        });
        light.submit(() -> lightResults.add(12), b.pack(), () -> 38);
        for (int i = 0; i < 2; i++) {
            if (!genDriver.one() || !lightDriver.one()) throw new IllegalStateException();
        }
        if (!lightDriver.one()) throw new IllegalStateException();
        rows.add("before_visible|" + old.getQueueLevel() + "|" + other.getQueueLevel() + "|" + unloaded);
        visible.put(a, old);
        visible.put(b, other);
        drain(genDriver, genWorker);
        drain(lightDriver, lightWorker);
        rows.add(row("generation", genResults));
        rows.add(row("light", lightResults));
        genResults.clear();
        lightResults.clear();

        light.submit(() -> lightResults.add(16), a.pack(), () -> visible.get(a).getQueueLevel());
        if (!lightDriver.one()) throw new IllegalStateException();
        old.setTicketLevel(40);
        old.update();
        if (!genDriver.one() || !lightDriver.one()) throw new IllegalStateException();
        light.submit(() -> lightResults.add(17), b.pack(), () -> 38);
        drain(lightDriver, lightWorker);
        rows.add(row("shared_queue_race", lightResults));
        lightResults.clear();

        gen.submit(() -> genResults.add(3), a.pack(), old::getQueueLevel);
        old.setTicketLevel(unloaded);
        old.update();
        var replacement = new Holder(a, 35, listener);
        replacement.update();
        gen.submit(() -> genResults.add(4), a.pack(), replacement::getQueueLevel);
        light.submit(() -> lightResults.add(13), a.pack(), () -> {
            var holder = visible.get(a);
            return holder == null ? unloaded : Math.min(holder.getQueueLevel(), unloaded);
        });
        for (int i = 0; i < 2; i++) {
            if (!genDriver.one() || !lightDriver.one()) throw new IllegalStateException();
        }
        if (!lightDriver.one()) throw new IllegalStateException();
        rows.add("replaced|" + visible.get(a).getQueueLevel() + "|" + replacement.getQueueLevel());
        visible.put(a, replacement);
        light.submit(() -> lightResults.add(14), a.pack(), () -> {
            var holder = visible.get(a);
            return holder == null ? unloaded : Math.min(holder.getQueueLevel(), unloaded);
        });
        light.submit(() -> lightResults.add(15), b.pack(), () -> 38);
        drain(genDriver, genWorker);
        drain(lightDriver, lightWorker);
        rows.add(row("generation_replaced", genResults));
        rows.add(row("light_replaced", lightResults));

        System.out.println("BEGIN_RESULT");
        for (String row : rows) System.out.println(row);
        System.out.println("END_RESULT");
    }
}
