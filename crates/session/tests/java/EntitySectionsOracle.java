import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.SplittableRandom;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;
import java.util.stream.Stream;
import net.minecraft.core.BlockPos;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.entity.ChunkEntities;
import net.minecraft.world.level.entity.EntityAccess;
import net.minecraft.world.level.entity.EntityInLevelCallback;
import net.minecraft.world.level.entity.EntityPersistentStorage;
import net.minecraft.world.level.entity.LevelCallback;
import net.minecraft.world.level.entity.PersistentEntitySectionManager;
import net.minecraft.world.level.entity.Visibility;
import net.minecraft.world.phys.AABB;

/** Exercises the game's real section manager with synthetic live entities. */
public final class EntitySectionsOracle {
    private static final class Stub implements EntityAccess {
        final int id;
        final int token;
        final boolean always;
        int x, y, z;
        EntityInLevelCallback callback = EntityInLevelCallback.NULL;

        Stub(int id, int token, int x, int y, int z, boolean always) {
            this.id = id;
            this.token = token;
            this.x = x;
            this.y = y;
            this.z = z;
            this.always = always;
        }

        public int getId() { return id; }
        public UUID getUUID() { return new UUID(0, token); }
        public boolean isRemoved() { return false; }
        public BlockPos blockPosition() { return new BlockPos(x, y, z); }
        public AABB getBoundingBox() { return null; }
        public void setLevelCallback(EntityInLevelCallback callback) { this.callback = callback; }
        public Stream<Stub> getSelfAndPassengers() { return Stream.of(this); }
        public Stream<Stub> getPassengersAndSelf() { return Stream.of(this); }
        public void setRemoved(Entity.RemovalReason reason) { callback.onRemove(reason); }
        public boolean shouldBeSaved() { return false; }
        public boolean isAlwaysTicking() { return always; }
    }

    private final List<String> events = new ArrayList<>();
    private final Map<Integer, Stub> entities = new HashMap<>();
    private final LevelCallback<Stub> callbacks = new LevelCallback<>() {
        public void onCreated(Stub e) { events.add("C" + e.token); }
        public void onDestroyed(Stub e) { events.add("D" + e.token); }
        public void onTickingStart(Stub e) { events.add("T+" + e.token); }
        public void onTickingEnd(Stub e) { events.add("T-" + e.token); }
        public void onTrackingStart(Stub e) { events.add("V+" + e.token); }
        public void onTrackingEnd(Stub e) { events.add("V-" + e.token); }
        public void onSectionChange(Stub e) { events.add("S" + e.token); }
    };
    private final EntityPersistentStorage<Stub> storage = new EntityPersistentStorage<>() {
        public CompletableFuture<ChunkEntities<Stub>> loadEntities(ChunkPos pos) {
            // The oracle explicitly drives entity additions; no disk load completes.
            return new CompletableFuture<>();
        }
        public void storeEntities(ChunkEntities<Stub> entities) {}
        public void flush(boolean synchronize) {}
    };
    private final PersistentEntitySectionManager<Stub> manager =
            new PersistentEntitySectionManager<>(Stub.class, callbacks, storage);

    private void row(String action) {
        String eventText = events.isEmpty() ? "-" : String.join(",", events);
        List<String> visible = new ArrayList<>();
        for (Stub entity : manager.getEntityGetter().getAll()) {
            visible.add(entity.id + ":" + entity.token);
        }
        String visibleText = visible.isEmpty() ? "-" : String.join(",", visible);
        System.out.println("S " + action + " " + eventText + " " + visibleText);
        events.clear();
    }

    private void add(int id, int token, int x, int y, int z, boolean always, boolean created) {
        Stub entity = new Stub(id, token, x, y, z, always);
        boolean added;
        if (created) {
            added = manager.addNewEntity(entity);
        } else {
            boolean present = manager.isLoaded(entity.getUUID());
            manager.addLegacyChunkEntities(Stream.of(entity));
            added = !present && manager.isLoaded(entity.getUUID());
        }
        if (added) entities.put(token, entity);
        row("A " + id + " " + token + " " + x + " " + y + " " + z + " " + always
                + " " + created + " " + added);
    }

    private void status(int x, int z, int status) {
        manager.updateChunkStatus(new ChunkPos(x, z), Visibility.values()[status]);
        row("V " + x + " " + z + " " + status);
    }

    private void move(int token, int x, int y, int z) {
        Stub entity = entities.get(token);
        entity.x = x;
        entity.y = y;
        entity.z = z;
        entity.callback.onMove();
        row("M " + token + " " + x + " " + y + " " + z);
    }

    private void remove(int token, boolean destroy) {
        Stub entity = entities.remove(token);
        entity.callback.onRemove(destroy ? Entity.RemovalReason.DISCARDED
                : Entity.RemovalReason.UNLOADED_TO_CHUNK);
        row("R " + token + " " + destroy);
    }

    public static void main(String[] args) {
        EntitySectionsOracle oracle = new EntitySectionsOracle();
        oracle.add(1, 1, 0, -1, 0, false, true);
        oracle.add(2, 2, 0, 17, 0, false, false);
        oracle.add(3, 3, 0, 2, 0, false, true);
        oracle.add(4, 4, 0, 3, 0, true, true);
        oracle.add(5, 5, 0, 8, 0, false, true);
        oracle.status(0, 0, 2);
        oracle.status(0, 0, 0);
        oracle.status(1, 0, 1);
        oracle.move(1, 16, 0, 0);
        oracle.move(1, 0, 0, 0);
        oracle.remove(1, true);
        oracle.add(4, 6, 0, 0, 0, false, true);
        oracle.add(9, 4, 0, 0, 0, false, true);
        oracle.status(-2_097_152, 0, 1);
        oracle.add(7, 7, 33_554_432, 8_388_608, 0, false, false);
        oracle.status(2_097_152, 0, 2);
        oracle.move(7, -33_554_432, -8_388_608, 0);

        SplittableRandom random = new SplittableRandom(0x5023_263L);
        for (int i = 0; i < 1_200; ++i) {
            int op = random.nextInt(100);
            if (op < 38 || oracle.entities.isEmpty()) {
                oracle.add(random.nextInt(-15, 16), random.nextInt(-35, 36),
                        random.nextInt(-40, 41), random.nextInt(-40, 41),
                        random.nextInt(-40, 41), random.nextInt(9) == 0,
                        random.nextBoolean());
            } else if (op < 62) {
                List<Stub> live = new ArrayList<>(oracle.entities.values());
                Stub entity = live.get(random.nextInt(live.size()));
                oracle.move(entity.token, random.nextInt(-40, 41), random.nextInt(-40, 41),
                        random.nextInt(-40, 41));
            } else if (op < 76) {
                List<Stub> live = new ArrayList<>(oracle.entities.values());
                Stub entity = live.get(random.nextInt(live.size()));
                oracle.remove(entity.token, random.nextBoolean());
            } else {
                oracle.status(random.nextInt(-3, 3), random.nextInt(-3, 3), random.nextInt(3));
            }
        }
    }
}
