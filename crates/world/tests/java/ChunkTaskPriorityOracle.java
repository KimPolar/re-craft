import it.unimi.dsi.fastutil.longs.Long2ObjectLinkedOpenHashMap;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkTaskPriorityQueue;
import net.minecraft.world.level.ChunkPos;

/** Exercise the actual 26.3 queue; executor scheduling is tested separately. */
public class ChunkTaskPriorityOracle {
    static final java.io.PrintStream OUT = System.out;
    record Task(int id) implements Runnable {
        @Override public void run() { throw new AssertionError("tasks must not execute while queued"); }
    }

    static Method method(String name, Class<?>... types) throws Exception {
        var method = ChunkTaskPriorityQueue.class.getDeclaredMethod(name, types);
        method.setAccessible(true);
        return method;
    }

    static String ids(List<Runnable> tasks) {
        var values = new ArrayList<String>();
        for (var task : tasks) values.add(Integer.toString(((Task) task).id()));
        return String.join(",", values);
    }

    @SuppressWarnings("unchecked")
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var queue = new ChunkTaskPriorityQueue("oracle");
        var submit = method("submit", Runnable.class, long.class, int.class);
        var resort = method("resortChunkTasks", int.class, ChunkPos.class, int.class);
        var release = method("release", long.class, boolean.class);
        Field top = ChunkTaskPriorityQueue.class.getDeclaredField("topPriorityQueueIndex");
        top.setAccessible(true);
        Field buckets = ChunkTaskPriorityQueue.class.getDeclaredField("queuesPerPriority");
        buckets.setAccessible(true);
        for (String line : Files.readAllLines(Path.of(args[0]))) {
            String[] words = line.split(" ");
            switch (words[0]) {
                case "S" -> submit.invoke(queue, new Task(Integer.parseInt(words[3])),
                    Long.parseUnsignedLong(words[1]), Integer.parseInt(words[2]));
                case "R" -> resort.invoke(queue, Integer.parseInt(words[2]),
                    ChunkPos.unpack(Long.parseUnsignedLong(words[1])), Integer.parseInt(words[3]));
                case "C" -> release.invoke(queue, Long.parseUnsignedLong(words[1]), words[2].equals("1"));
                case "P" -> {
                    int priority = top.getInt(queue);
                    var batch = queue.pop();
                    if (batch == null) OUT.println("TRACE|P|-");
                    else OUT.println("TRACE|P|" + priority + "|" +
                        Long.toUnsignedString(batch.chunkPos()) + "|" + ids(batch.tasks()));
                }
                case "I" -> {
                    var rows = new ArrayList<String>();
                    var levels = (List<Long2ObjectLinkedOpenHashMap<List<Runnable>>>) buckets.get(queue);
                    for (int priority = 0; priority < levels.size(); priority++) {
                        for (var entry : levels.get(priority).long2ObjectEntrySet()) {
                            rows.add(priority + ":" + Long.toUnsignedString(entry.getLongKey()) + ":" + ids(entry.getValue()));
                        }
                    }
                    OUT.println("TRACE|I|" + String.join(";", rows));
                }
                default -> throw new IllegalArgumentException(line);
            }
        }
    }
}
