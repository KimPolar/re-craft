import com.google.gson.JsonParser;
import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.stats.ServerStatsCounter;
import net.minecraft.stats.Stats;
import net.minecraft.stats.StatsCounter;
import net.minecraft.util.datafix.DataFixers;
import net.minecraft.world.item.Items;

/** Compare the real 26.3 statistic codec and increment arithmetic. */
public final class StatisticsOracle {
    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var folder = Path.of(args[1]);
        var shield = Stats.ITEM_USED.get(Items.SHIELD);
        var apple = Stats.ITEM_USED.get(Items.APPLE);
        var blocked = Stats.CUSTOM.get(Stats.DAMAGE_BLOCKED_BY_SHIELD);
        if (args[0].equals("produce")) {
            int[] starts = {Integer.MIN_VALUE, -1, 0, 1, Integer.MAX_VALUE - 1, Integer.MAX_VALUE};
            int[] increments = {Integer.MIN_VALUE, -10, -1, 0, 1, 10, Integer.MAX_VALUE};
            for (int start : starts) for (int amount : increments) {
                var counter = new StatsCounter();
                counter.setValue(null, shield, start);
                counter.increment(null, shield, amount);
                out.printf("S %d %d %d%n", start, amount, counter.getValue(shield));
            }
            var counter = new ServerStatsCounter(null, folder.resolve("java_stats.json"));
            counter.parse(DataFixers.getDataFixer(), JsonParser.parseString(
                "{\"DataVersion\":5023,\"stats\":{\"minecraft:used\":{\"minecraft:shield\":4,\"minecraft:apple\":5},\"minecraft:custom\":{\"minecraft:jump\":3}}}"));
            counter.increment(null, shield, 3);
            counter.increment(null, blocked, 40);
            counter.save();
            out.println("JAVA_STATS_OK");
        } else if (args[0].equals("verify")) {
            var counter = new ServerStatsCounter(null, folder.resolve("absent.json"));
            counter.parse(DataFixers.getDataFixer(), JsonParser.parseString(Files.readString(folder.resolve("rust_stats.json"))));
            out.printf("VALUES %d %d %d%n", counter.getValue(shield), counter.getValue(apple), counter.getValue(blocked));
        } else {
            throw new IllegalArgumentException("unknown mode");
        }
    }
}
