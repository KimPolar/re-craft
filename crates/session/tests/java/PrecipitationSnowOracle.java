import java.util.List;
import java.util.function.Predicate;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.BiomeGenerationSettings;
import net.minecraft.world.level.biome.BiomeSpecialEffects;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.SnowLayerBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.phys.AABB;

/** Exercise the real 26.3 precipitation tick and snow entity push. */
public class PrecipitationSnowOracle {
    static class ProbeEntity extends ItemEntity {
        boolean moved;
        double delta;
        ProbeEntity() { super(null, (Level) null); }
        @Override public void teleportRelative(double x, double y, double z) {
            if (x != 0 || z != 0) throw new AssertionError("unexpected horizontal push");
            moved = true;
            delta = y;
        }
    }

    static class World extends ServerLevel {
        Holder<Biome> biome;
        BlockState top;
        GameRules rules;
        ProbeEntity entity;
        int brightness;
        int writes;
        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public BlockPos getHeightmapPos(Heightmap.Types type, BlockPos pos) {
            return new BlockPos(pos.getX(), 1, pos.getZ());
        }
        @Override public Holder<Biome> getBiome(BlockPos pos) { return biome; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return pos.getY() == 0 ? Blocks.STONE.defaultBlockState()
                : pos.getY() == 1 ? top : Blocks.AIR.defaultBlockState();
        }
        @Override public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        @Override public int getSeaLevel() { return 63; }
        @Override public boolean isInsideBuildHeight(int y) { return y >= 0 && y < 32; }
        @Override public int getBrightness(LightLayer layer, BlockPos pos) { return brightness; }
        @Override public boolean isRaining() { return true; }
        @Override public GameRules getGameRules() { return rules; }
        @Override public List<Entity> getEntities(Entity except, AABB area, Predicate<? super Entity> predicate) {
            return entity != null && entity.getBoundingBox().intersects(area) && predicate.test(entity)
                ? List.of(entity) : List.of();
        }
        @Override public boolean setBlockAndUpdate(BlockPos pos, BlockState state) {
            if (pos.getY() != 1) throw new AssertionError("unexpected snowfall position " + pos);
            top = state;
            writes++;
            return true;
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var entity = (ProbeEntity) unsafe.allocateInstance(ProbeEntity.class);
        world.rules = new GameRules(FeatureFlags.DEFAULT_FLAGS);
        var randomField = Level.class.getDeclaredField("random");
        randomField.setAccessible(true);
        var pos = new BlockPos(16_000_008, 0, -16_000_008);
        for (int temperature = 0; temperature < 2; temperature++) {
            world.biome = Holder.direct(new Biome.BiomeBuilder()
                .temperature(temperature == 0 ? 0.0f : 0.15f).downfall(0.5f).hasPrecipitation(true)
                .specialEffects(new BiomeSpecialEffects.Builder().waterColor(0).build())
                .generationSettings(BiomeGenerationSettings.EMPTY).build());
            for (int brightness : new int[] {0, 9, 10}) {
                world.brightness = brightness;
                for (int limit : new int[] {0, 1, 2, 8}) {
                    world.rules.set(GameRules.MAX_SNOW_ACCUMULATION_HEIGHT, limit, null);
                    for (int oldLayers = 0; oldLayers <= 8; oldLayers++) {
                        for (boolean present : new boolean[] {false, true}) {
                            for (long seed : new long[] {0, 42}) {
                                world.top = oldLayers == 0 ? Blocks.AIR.defaultBlockState()
                                    : Blocks.SNOW.defaultBlockState().setValue(SnowLayerBlock.LAYERS, oldLayers);
                                world.entity = present ? entity : null;
                                entity.setBoundingBox(new AABB(pos.getX() + 0.2, 1, pos.getZ() + 0.2,
                                    pos.getX() + 0.8, 2.8, pos.getZ() + 0.8));
                                entity.moved = false;
                                entity.delta = 0;
                                var random = RandomSource.create(seed);
                                randomField.set(world, random);
                                world.writes = 0;
                                world.tickPrecipitation(pos);
                                int newLayers = world.top.is(Blocks.SNOW)
                                    ? world.top.getValue(SnowLayerBlock.LAYERS) : 0;
                                System.out.printf("S %d %d %d %d %b %d %d %d %s %d%n", temperature,
                                    brightness, limit, oldLayers, present, seed, world.writes, newLayers,
                                    entity.moved ? Double.toString(entity.delta) : "-", random.nextInt());
                            }
                        }
                    }
                }
            }
        }
        String[] neighbors = {"air", "cave_air", "void_air", "stone", "granite", "diorite", "andesite",
            "dirt", "coarse_dirt", "rooted_dirt", "clay", "ice", "snow_block", "netherrack"};
        for (String name : neighbors) {
            var block = BuiltInRegistries.BLOCK.getValue(Identifier.parse("minecraft:" + name));
            var initial = block.defaultBlockState();
            if (initial.getValues().findAny().isPresent()) throw new AssertionError("unexpected properties " + name);
            for (var direction : Direction.values()) {
                for (int layers = 1; layers <= 8; layers++) {
                    for (long seed : new long[] {0, 42}) {
                        world.writes = 0;
                        var updateRandom = RandomSource.create(seed);
                        var levelRandom = RandomSource.create(seed);
                        randomField.set(world, levelRandom);
                        var snow = Blocks.SNOW.defaultBlockState().setValue(SnowLayerBlock.LAYERS, layers);
                        var changed = pos.relative(direction);
                        var updated = initial.updateShape(world, null, pos, direction, changed, snow, updateRandom);
                        updated.handleNeighborChanged(world, pos, Blocks.SNOW, null, false);
                        System.out.printf("N %s %s %d %d %b %d %d %d%n", name, direction.getName(), layers, seed,
                            updated == initial, world.writes, updateRandom.nextInt(), levelRandom.nextInt());
                    }
                }
            }
        }
    }
}
