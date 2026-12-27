import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.component.DataComponentMap;
import net.minecraft.core.component.DataComponents;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.ProblemReporter;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.storage.TagValueInput;
import net.minecraft.world.phys.Vec3;

/** Observes actual 26.3 deserialization of an ordered entity-chunk list. */
public final class SavedEntityOrderOracle {
    static class Level extends ClientLevel {
        int nextId;
        Level() { super(null, null, null, null, 0, 0, null, false, 0L, 0); }
        @Override public int getNextEntityId() { return ++nextId; }
        @Override public net.minecraft.world.flag.FeatureFlagSet enabledFeatures() {
            return FeatureFlags.VANILLA_SET;
        }
    }

    private static CompoundTag record(char kind) {
        var tag = new CompoundTag();
        tag.putString("id", switch (kind) {
            case 'I' -> "minecraft:item";
            case 'O' -> "minecraft:experience_orb";
            case 'F' -> "minecraft:falling_block";
            default -> throw new AssertionError(kind);
        });
        tag.putIntArray("UUID", new int[] {0, 0, 0, kind});
        tag.store("Pos", Vec3.CODEC, new Vec3(8.5, 5.0, 8.5));
        tag.store("Motion", Vec3.CODEC, Vec3.ZERO);
        if (kind == 'I') {
            var stack = new CompoundTag();
            stack.putString("id", "minecraft:stone");
            stack.putInt("count", 1);
            tag.put("Item", stack);
        } else if (kind == 'O') {
            tag.putShort("Value", (short) 1);
        } else {
            tag.putString("BlockState", "minecraft:sand");
        }
        return tag;
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Items.STONE.builtInRegistryHolder().bindComponents(
                DataComponentMap.builder().set(DataComponents.MAX_STACK_SIZE, 64).build());
        var lookup = VanillaRegistries.createWorldLookup();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        for (String order : List.of("IOF", "IFO", "OIF", "OFI", "FIO", "FOI")) {
            var level = (Level) unsafe.allocateInstance(Level.class);
            level.nextId = 1; // One player already exists in the session.
            var records = order.chars().mapToObj(kind -> record((char) kind)).toList();
            var input = TagValueInput.create(ProblemReporter.DISCARDING, lookup, records);
            var loaded = EntityType.loadEntitiesRecursive(input, level, EntitySpawnReason.LOAD).toList();
            if (loaded.size() != 3) throw new AssertionError("cannot load " + order + ": " + loaded);
            var ids = new int[3];
            for (int index = 0; index < loaded.size(); index++) {
                if (loaded.get(index).getUUID().getLeastSignificantBits() != order.charAt(index)) {
                    throw new AssertionError("unexpected entity order for " + order);
                }
                int slot = "IOF".indexOf(order.charAt(index));
                ids[slot] = loaded.get(index).getId();
            }
            out.println("O " + order + " " + ids[0] + " " + ids[1] + " " + ids[2]);
        }
    }
}
