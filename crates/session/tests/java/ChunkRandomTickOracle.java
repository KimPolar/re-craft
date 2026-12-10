import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.LevelChunkSection;
import net.minecraft.world.level.chunk.PalettedContainerFactory;

public class ChunkRandomTickOracle {
    private static final class World extends ServerLevel {
        List<String> events;
        BlockPos last;

        World() {
            super(null, null, null, null, null, null, false, 0, List.of(), false);
        }

        void setPositionSeed(int seed) { randValue = seed; }

        @Override public BlockPos getBlockRandomPos(int x, int y, int z, int mask) {
            last = super.getBlockRandomPos(x, y, z, mask);
            return last;
        }

        @Override public void tickPrecipitation(BlockPos pos) {
            events.add("P" + coords(pos));
        }
    }

    private static final class Chunk extends LevelChunk {
        ChunkPos pos;
        LevelChunkSection[] currentSections;

        Chunk() { super(null, new ChunkPos(0, 0)); }
        @Override public ChunkPos getPos() { return pos; }
        @Override public LevelChunkSection[] getSections() { return currentSections; }
        @Override public int getSectionYFromSectionIndex(int index) { return index - 1; }
    }

    private static final class Section extends LevelChunkSection {
        World world;
        boolean active;

        Section() { super((PalettedContainerFactory) null); }
        @Override public boolean isRandomlyTicking() { return active; }
        @Override public BlockState getBlockState(int x, int y, int z) {
            world.events.add("B" + coords(world.last));
            return Blocks.AIR.defaultBlockState();
        }
    }

    private static String coords(BlockPos pos) {
        return pos.getX() + "," + pos.getY() + "," + pos.getZ();
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var randomField = Level.class.getDeclaredField("random");
        randomField.setAccessible(true);
        var chunks = new Chunk[2];
        for (int c = 0; c < 2; c++) {
            chunks[c] = (Chunk) unsafe.allocateInstance(Chunk.class);
            chunks[c].pos = c == 0 ? new ChunkPos(-2, 3) : new ChunkPos(5, -7);
            chunks[c].currentSections = new LevelChunkSection[3];
            for (int s = 0; s < 3; s++) {
                var section = (Section) unsafe.allocateInstance(Section.class);
                section.world = world;
                chunks[c].currentSections[s] = section;
            }
        }
        for (int speed : new int[] {0, 1, 3, 12}) {
            for (long seed = 0; seed < 64; seed++) {
                for (int positionSeed : new int[] {0, -1, 123}) {
                    for (int pattern = 0; pattern < 3; pattern++) {
                        int[] masks = switch (pattern) {
                            case 0 -> new int[] {0, 0};
                            case 1 -> new int[] {1, 5};
                            default -> new int[] {6, 2};
                        };
                        for (int c = 0; c < 2; c++) {
                            for (int s = 0; s < 3; s++) {
                                ((Section) chunks[c].currentSections[s]).active = (masks[c] & (1 << s)) != 0;
                            }
                        }
                        var random = RandomSource.create(seed);
                        randomField.set(world, random);
                        world.setPositionSeed(positionSeed);
                        world.events = new ArrayList<>();
                        for (var chunk : chunks) world.tickChunk(chunk, speed);
                        int nextRandom = random.nextInt();
                        BlockPos nextPosition = world.getBlockRandomPos(0, 0, 0, 15);
                        System.out.printf("T %d %d %d %d %s %d %s%n", speed, seed, positionSeed, pattern,
                            world.events.isEmpty() ? "-" : String.join(";", world.events),
                            nextRandom, coords(nextPosition));
                    }
                }
            }
        }
    }
}
