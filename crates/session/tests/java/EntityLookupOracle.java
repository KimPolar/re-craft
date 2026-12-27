import java.util.SplittableRandom;
import java.util.UUID;
import java.util.stream.Stream;
import net.minecraft.core.BlockPos;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.level.entity.EntityAccess;
import net.minecraft.world.level.entity.EntityInLevelCallback;
import net.minecraft.world.level.entity.EntityLookup;
import net.minecraft.world.phys.AABB;

/** Exercises the installed game's real EntityLookup with synthetic entities. */
public final class EntityLookupOracle {
    private static final class Stub implements EntityAccess {
        final int id;
        final int token;
        final int value;

        Stub(int id, int token, int value) {
            this.id = id;
            this.token = token;
            this.value = value;
        }

        public int getId() { return id; }
        public UUID getUUID() { return new UUID(0, token); }
        public boolean isRemoved() { return false; }
        public BlockPos blockPosition() { return BlockPos.ZERO; }
        public AABB getBoundingBox() { return null; }
        public void setLevelCallback(EntityInLevelCallback callback) {}
        public Stream<Stub> getSelfAndPassengers() { return Stream.of(this); }
        public Stream<Stub> getPassengersAndSelf() { return Stream.of(this); }
        public void setRemoved(Entity.RemovalReason reason) {}
        public boolean shouldBeSaved() { return false; }
        public boolean isAlwaysTicking() { return false; }
    }

    private final EntityLookup<Stub> lookup = new EntityLookup<>();
    private int sequence;

    private void step(char operation, int id, int token) {
        Stub entity = new Stub(id, token, sequence++);
        if (operation == 'A') {
            lookup.add(entity);
        } else {
            lookup.remove(entity);
        }

        Stub byId = lookup.getEntity(id);
        Stub byUuid = lookup.getEntity(entity.getUUID());
        long hash = 0xcbf29ce484222325L;
        int count = 0;
        for (Stub tracked : lookup.getAllEntities()) {
            hash = (hash ^ tracked.id) * 0x100000001b3L;
            hash = (hash ^ tracked.token) * 0x100000001b3L;
            hash = (hash ^ tracked.value) * 0x100000001b3L;
            ++count;
        }
        System.out.printf("L %c %d %d %d %d %d %d %s %d%n", operation, id, token,
                entity.value, lookup.count(), byId == null ? -1 : byId.value,
                byUuid == null ? -1 : byUuid.value, Long.toUnsignedString(hash), count);
    }

    public static void main(String[] args) {
        EntityLookupOracle oracle = new EntityLookupOracle();
        oracle.step('A', Integer.MIN_VALUE, -1);
        oracle.step('A', Integer.MAX_VALUE, Integer.MAX_VALUE);
        oracle.step('A', -1, -1);
        oracle.step('A', Integer.MIN_VALUE, 0);
        oracle.step('R', Integer.MIN_VALUE, -1);
        oracle.step('A', Integer.MIN_VALUE, 1);
        oracle.step('R', Integer.MAX_VALUE, Integer.MAX_VALUE);

        SplittableRandom random = new SplittableRandom(0x263_5023L);
        for (int i = 0; i < 2_000; ++i) {
            char operation = random.nextInt(100) < 65 ? 'A' : 'R';
            oracle.step(operation, random.nextInt(-128, 129), random.nextInt(-192, 193));
        }
        for (int i = 0; i < 2_500; ++i) {
            int id = -1_000_000 - i;
            int token = 1_000_000 + i;
            oracle.step('A', id, token);
            oracle.step('R', id, token);
        }
    }
}
