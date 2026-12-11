import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.tags.FluidTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.BiomeGenerationSettings;
import net.minecraft.world.level.biome.BiomeSpecialEffects;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.LiquidBlock;
import net.minecraft.world.level.block.SnowLayerBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;

/** Real 26.3 precipitation and water-neighbor callbacks on a controlled level. */
public class PrecipitationFreezeOracle {
    static class World extends ServerLevel {
        Holder<Biome> biome;
        GameRules rules;
        Map<BlockPos, BlockState> blocks;
        List<String> scheduled;
        BlockPos center;
        int brightness;
        boolean raining;
        int writes;

        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public BlockPos getHeightmapPos(Heightmap.Types type, BlockPos pos) {
            return new BlockPos(pos.getX(), center.getY() + 1, pos.getZ());
        }
        @Override public Holder<Biome> getBiome(BlockPos pos) { return biome; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
        @Override public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        @Override public int getSeaLevel() { return 63; }
        @Override public boolean isInsideBuildHeight(int y) { return y >= 0 && y < 32; }
        @Override public int getBrightness(LightLayer layer, BlockPos pos) { return brightness; }
        @Override public boolean isRaining() { return raining; }
        @Override public GameRules getGameRules() { return rules; }
        @Override public void scheduleTick(BlockPos pos, Fluid fluid, int delay) {
            scheduled.add((pos.getX() - center.getX()) + "," + (pos.getY() - center.getY()) + ","
                + (pos.getZ() - center.getZ()) + ":" + delay + ":"
                + (fluid == Fluids.WATER ? "source" : "flowing"));
        }
        @Override public void scheduleTick(BlockPos pos, Block block, int delay) {
            var name = block == Blocks.SAND ? "sand" : block == Blocks.RED_SAND ? "red_sand"
                : block == Blocks.GRAVEL ? "gravel" : "unknown";
            scheduled.add((pos.getX() - center.getX()) + "," + (pos.getY() - center.getY()) + ","
                + (pos.getZ() - center.getZ()) + ":" + delay + ":" + name);
        }
        @Override public boolean setBlockAndUpdate(BlockPos pos, BlockState state) {
            blocks.put(pos.immutable(), state);
            writes++;
            // These are Level's neighbor and shape orders. Only water neighbors
            // and falling blocks can have effects; the other blocks are inert.
            for (var direction : new Direction[] {Direction.WEST, Direction.EAST, Direction.DOWN,
                    Direction.UP, Direction.NORTH, Direction.SOUTH}) {
                var neighbor = pos.relative(direction);
                var previous = getBlockState(neighbor);
                if (previous.is(Blocks.WATER))
                    previous.handleNeighborChanged(this, neighbor, state.getBlock(), null, false);
            }
            for (var direction : new Direction[] {Direction.WEST, Direction.EAST, Direction.NORTH,
                    Direction.SOUTH, Direction.DOWN, Direction.UP}) {
                var neighbor = pos.relative(direction);
                var previous = getBlockState(neighbor);
                if (previous.is(Blocks.WATER) || previous.is(Blocks.SAND)
                        || previous.is(Blocks.RED_SAND) || previous.is(Blocks.GRAVEL)) {
                    var updated = previous.updateShape(this, this, neighbor, direction.getOpposite(),
                        pos, state, random);
                    if (updated != previous) throw new AssertionError("unexpected water shape change");
                }
            }
            return true;
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", java.util.Collection.class);
        bind.setAccessible(true);
        bind.invoke(Fluids.WATER.builtInRegistryHolder(), List.of(FluidTags.WATER));
        bind.invoke(Fluids.FLOWING_WATER.builtInRegistryHolder(), List.of(FluidTags.WATER));
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        world.rules = new GameRules(FeatureFlags.DEFAULT_FLAGS);
        var randomField = Level.class.getDeclaredField("random");
        randomField.setAccessible(true);
        var directions = new Direction[] {Direction.WEST, Direction.EAST, Direction.NORTH, Direction.SOUTH};
        System.out.println("BEGIN_RESULT");
        for (boolean support : new boolean[] {false, true}) {
            bind.invoke(Blocks.ICE.builtInRegistryHolder(), List.of(support
                ? BlockTags.SUPPORT_OVERRIDE_SNOW_LAYER : BlockTags.CANNOT_SUPPORT_SNOW_LAYER));
            for (int temperature = 0; temperature < 2; temperature++) {
                world.biome = Holder.direct(new Biome.BiomeBuilder()
                    .temperature(temperature == 0 ? 0.0f : 0.15f).downfall(0.5f).hasPrecipitation(true)
                    .specialEffects(new BiomeSpecialEffects.Builder().waterColor(0).build())
                    .generationSettings(BiomeGenerationSettings.EMPTY).build());
                for (boolean raining : new boolean[] {false, true}) {
                    world.raining = raining;
                    for (int light : new int[] {0, 9, 10, 11}) {
                        world.brightness = light;
                        for (int limit : new int[] {0, 8}) {
                            world.rules.set(GameRules.MAX_SNOW_ACCUMULATION_HEIGHT, limit, null);
                            for (int level : new int[] {0, 1, 8}) {
                                for (int neighbors = 0; neighbors < 6; neighbors++) {
                                  for (int depth = 0; depth < 2; depth++) {
                                   for (boolean emptyTagged : new boolean[] {false, true}) {
                                    world.center = new BlockPos(16_000_008, depth, -15_999_992);
                                    bind.invoke(Fluids.EMPTY.builtInRegistryHolder(),
                                        emptyTagged ? List.of(FluidTags.WATER) : List.of());
                                    world.blocks = new HashMap<>();
                                    world.scheduled = new ArrayList<>();
                                    world.writes = 0;
                                    world.blocks.put(world.center, Blocks.WATER.defaultBlockState()
                                        .setValue(LiquidBlock.LEVEL, level));
                                    if (depth != 0) world.blocks.put(world.center.below(), Blocks.WATER.defaultBlockState());
                                    for (int i = 0; i < directions.length; i++) {
                                        var block = neighbors >= 3 && i == 0
                                            ? (neighbors == 3 ? Blocks.SAND : neighbors == 4 ? Blocks.RED_SAND : Blocks.GRAVEL).defaultBlockState()
                                            : neighbors == 2 || ((neighbors == 1 || neighbors >= 3) && i != 0)
                                                ? Blocks.WATER.defaultBlockState().setValue(LiquidBlock.LEVEL, i % 2 == 0 ? 1 : 0)
                                                : Blocks.STONE.defaultBlockState();
                                        world.blocks.put(world.center.relative(directions[i]), block);
                                    }
                                    var random = RandomSource.create(42);
                                    randomField.set(world, random);
                                    world.tickPrecipitation(world.center);
                                    var center = world.getBlockState(world.center);
                                    var top = world.getBlockState(world.center.above());
                                    var result = center.is(Blocks.ICE) ? "ice" : "water";
                                    var snow = top.is(Blocks.SNOW) ? top.getValue(SnowLayerBlock.LAYERS) : 0;
                                    var ticks = world.scheduled.isEmpty() ? "-" : String.join(";", world.scheduled);
                                    System.out.printf("R %b %d %b %d %d %d %d %d %b %s %d %d %d %s%n", support,
                                        temperature, raining, light, limit, level, neighbors, depth, emptyTagged,
                                        result, snow, world.writes, random.nextInt(), ticks);
                                   }
                                  }
                                }
                            }
                        }
                    }
                }
            }
        }
        System.out.println("END_RESULT");
    }
}
