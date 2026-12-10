import it.unimi.dsi.fastutil.objects.Object2IntOpenHashMap;
import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.MobCategory;
import net.minecraft.world.level.LocalMobCapCalculator;
import net.minecraft.world.level.NaturalSpawner;
import net.minecraft.world.level.PotentialCalculator;

public class NaturalSpawnCategoryOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        for (var category : MobCategory.values()) {
            System.out.printf("K %s %d %s %s%n", category.getSerializedName(),
                category.getMaxInstancesPerChunk(), category.isFriendly(), category.isPersistent());
        }
        var constructor = NaturalSpawner.SpawnState.class.getDeclaredConstructor(
            int.class, Object2IntOpenHashMap.class, PotentialCalculator.class, LocalMobCapCalculator.class);
        constructor.setAccessible(true);
        var categories = MobCategory.values();
        int[] chunks = {0, 1, 4, 16, 128, 288, 289, 290, 578, 4096, 1_000_000,
            Integer.MAX_VALUE, Integer.MIN_VALUE};
        for (int chunkCount : chunks) {
            for (int variant = 0; variant < 7; variant++) {
                var counts = new Object2IntOpenHashMap<MobCategory>();
                var values = new ArrayList<String>();
                for (int i = 0; i < categories.length - 1; i++) {
                    var category = categories[i];
                    int cap = category.getMaxInstancesPerChunk() * chunkCount / 289;
                    int value = switch (variant) {
                        case 0 -> 0;
                        case 1 -> cap - 1;
                        case 2 -> cap;
                        case 3 -> cap + 1;
                        case 4 -> -1;
                        case 5 -> Integer.MAX_VALUE;
                        default -> chunkCount + i * 1_234_567;
                    };
                    counts.put(category, value);
                    values.add(Integer.toString(value));
                }
                var state = constructor.newInstance(chunkCount, counts, null, null);
                for (boolean enemies : new boolean[] {false, true}) {
                    for (boolean persistent : new boolean[] {false, true}) {
                        List<MobCategory> selected = NaturalSpawner.getFilteredSpawningCategories(
                            state, enemies, persistent);
                        var names = selected.stream().map(MobCategory::getSerializedName).toList();
                        System.out.printf("C %d %s %s %s %s%n", chunkCount, enemies, persistent,
                            String.join(",", values), names.isEmpty() ? "-" : String.join(",", names));
                    }
                }
            }
        }
    }
}
