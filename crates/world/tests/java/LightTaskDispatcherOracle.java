import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.concurrent.Executor;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkTaskDispatcher;
import net.minecraft.util.thread.TaskScheduler;
import net.minecraft.world.level.ChunkPos;

/** Manually step the real dispatcher and its worker independently. */
public class LightTaskDispatcherOracle {
    static final java.io.PrintStream OUT = System.out;
    static class Manual implements Executor {
        final ArrayDeque<Runnable> pending = new ArrayDeque<>();
        int inlineNext = 0;
        @Override public void execute(Runnable task) {
            if (inlineNext > 0 && pending.isEmpty()) {
                inlineNext--;
                task.run();
            } else pending.addLast(task);
        }
        boolean one() {
            var task = pending.pollFirst();
            if (task == null) return false;
            task.run();
            return true;
        }
    }
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var driver = new Manual();
        var worker = new Manual();
        var dispatcher = new ChunkTaskDispatcher(TaskScheduler.wrapExecutor("light-oracle", worker), driver);
        var levels = new HashMap<Long, Integer>();
        var events = new ArrayList<String>();
        for (String line : Files.readAllLines(Path.of(args[0]))) {
            String[] words = line.split(" ");
            switch (words[0]) {
                case "L" -> levels.put(Long.parseUnsignedLong(words[1]), Integer.parseInt(words[2]));
                case "A" -> worker.inlineNext = Integer.parseInt(words[1]);
                case "S" -> {
                    long key = Long.parseUnsignedLong(words[1]);
                    int task = Integer.parseInt(words[3]);
                    if (words[2].equals("dynamic"))
                        dispatcher.submit(() -> events.add("T" + task), key, () -> levels.get(key));
                    else {
                        int priority = Integer.parseInt(words[2]);
                        dispatcher.submit(() -> events.add("T" + task), key, () -> priority);
                    }
                }
                case "R" -> {
                    long key = Long.parseUnsignedLong(words[1]);
                    dispatcher.onLevelChange(ChunkPos.unpack(key), () -> levels.get(key),
                        Integer.parseInt(words[2]), value -> levels.put(key, value));
                }
                case "C" -> {
                    long key = Long.parseUnsignedLong(words[1]);
                    int completion = Integer.parseInt(words[3]);
                    dispatcher.release(key, () -> events.add("C" + completion), words[2].equals("1"));
                }
                case "D" -> OUT.println("TRACE|D|" + driver.one());
                case "W" -> OUT.println("TRACE|W|" + worker.one());
                case "I" -> {
                    OUT.println("TRACE|I|" + worker.pending.size() + "|" + dispatcher.hasWork() + "|" + String.join(",", events));
                    events.clear();
                }
                default -> throw new IllegalArgumentException(line);
            }
        }
    }
}
