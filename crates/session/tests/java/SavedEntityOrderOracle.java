import java.util.List;
import java.util.concurrent.CompletableFuture;
import net.minecraft.SharedConstants;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.component.DataComponentMap;
import net.minecraft.core.component.DataComponents;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.ProblemReporter;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.entity.ChunkEntities;
import net.minecraft.world.level.entity.EntityPersistentStorage;
import net.minecraft.world.level.entity.LevelCallback;
import net.minecraft.world.level.entity.PersistentEntitySectionManager;
import net.minecraft.world.level.entity.Visibility;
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

    private static String visible(PersistentEntitySectionManager<Entity> manager) {
        var ids = new java.util.ArrayList<String>();
        for (Entity entity : manager.getEntityGetter().getAll()) {
            ids.add(Integer.toString(entity.getId()));
        }
        return ids.isEmpty() ? "-" : String.join(",", ids);
    }

    /** Complete an actual section-manager load before its end-of-tick drain. */
    private static void timing(Level level, net.minecraft.core.HolderLookup.Provider lookup,
            java.io.PrintStream out) {
        var completion = new CompletableFuture<ChunkEntities<Entity>>();
        EntityPersistentStorage<Entity> storage = new EntityPersistentStorage<>() {
            public CompletableFuture<ChunkEntities<Entity>> loadEntities(ChunkPos pos) {
                return completion;
            }
            public void storeEntities(ChunkEntities<Entity> entities) {}
            public void flush(boolean synchronize) {}
        };
        LevelCallback<Entity> callbacks = new LevelCallback<>() {
            public void onCreated(Entity entity) {}
            public void onDestroyed(Entity entity) {}
            public void onTickingStart(Entity entity) {}
            public void onTickingEnd(Entity entity) {}
            public void onTrackingStart(Entity entity) {}
            public void onTrackingEnd(Entity entity) {}
            public void onSectionChange(Entity entity) {}
        };
        var manager = new PersistentEntitySectionManager<>(Entity.class, callbacks, storage);
        var chunk = new ChunkPos(0, 0);
        manager.updateChunkStatus(chunk, Visibility.TICKING);
        var records = List.of(record('I'), record('O'), record('F'));
        var input = TagValueInput.create(ProblemReporter.DISCARDING, lookup, records);
        var loaded = EntityType.loadEntitiesRecursive(input, level, EntitySpawnReason.LOAD).toList();
        if (loaded.size() != 3) throw new AssertionError("cannot load timing records");
        completion.complete(new ChunkEntities<>(chunk, loaded));
        String afterLoad = visible(manager);

        var fresh = record('I');
        fresh.putIntArray("UUID", new int[] {0, 0, 0, 100});
        var freshInput = TagValueInput.create(ProblemReporter.DISCARDING, lookup, List.of(fresh));
        var created = EntityType.loadEntitiesRecursive(freshInput, level, EntitySpawnReason.LOAD)
                .findFirst().orElseThrow();
        if (!manager.addNewEntity(created)) throw new AssertionError("cannot add fresh entity");
        String beforeTick = visible(manager);
        manager.tick();
        out.println("T " + afterLoad + " " + beforeTick + " " + visible(manager));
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
        var level = (Level) unsafe.allocateInstance(Level.class);
        level.nextId = 1;
        timing(level, lookup, out);
    }
}
