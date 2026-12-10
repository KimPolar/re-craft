import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.tags.FluidTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.BiomeGenerationSettings;
import net.minecraft.world.level.biome.BiomeSpecialEffects;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.LiquidBlock;
import net.minecraft.world.level.block.LeavesBlock;
import net.minecraft.world.level.block.SnowLayerBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.BlockStateProperties;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.phys.AABB;

public class PrecipitationRainOracle {
    static class World extends ServerLevel {
        Holder<Biome> biome;
        BlockState surface;
        BlockState top;
        GameRules rules;
        int writes;
        int brightness;
        int entityQueries;
        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public BlockPos getHeightmapPos(Heightmap.Types type, BlockPos pos) { return new BlockPos(pos.getX(), 1, pos.getZ()); }
        @Override public Holder<Biome> getBiome(BlockPos pos) { return biome; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return pos.getY() == 0 ? surface : pos.getY() == 1 && top != null ? top : Blocks.AIR.defaultBlockState();
        }
        @Override public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        @Override public List<Entity> getEntities(Entity except, AABB area, java.util.function.Predicate<? super Entity> predicate) {
            entityQueries++;
            return List.of();
        }
        @Override public int getSeaLevel() { return 63; }
        @Override public boolean isInsideBuildHeight(int y) { return y >= 0 && y < 32; }
        @Override public int getBrightness(LightLayer layer, BlockPos pos) { return brightness; }
        @Override public boolean isRaining() { return true; }
        @Override public GameRules getGameRules() { return rules; }
        @Override public boolean setBlockAndUpdate(BlockPos pos, BlockState state) { writes++; return true; }
    }
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        world.rules = new GameRules(FeatureFlags.DEFAULT_FLAGS);
        var randomField = Level.class.getDeclaredField("random");
        randomField.setAccessible(true);
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", java.util.Collection.class);
        bind.setAccessible(true);
        bind.invoke(Fluids.WATER.builtInRegistryHolder(), List.of(FluidTags.WATER));
        bind.invoke(Fluids.FLOWING_WATER.builtInRegistryHolder(), List.of(FluidTags.WATER));
        String[] names = {"stone", "granite", "diorite", "andesite", "dirt", "coarse_dirt",
            "rooted_dirt", "sand", "red_sand", "gravel", "clay", "ice", "snow_block", "netherrack",
            "grass_block", "mycelium", "podzol", "water", "lava", "oak_leaves", "spruce_leaves",
            "birch_leaves", "jungle_leaves", "acacia_leaves", "dark_oak_leaves", "mangrove_leaves",
            "cherry_leaves", "pale_oak_leaves", "red_poplar_leaves", "orange_poplar_leaves",
            "yellow_poplar_leaves", "azalea_leaves", "flowering_azalea_leaves"};
        float[] temperatures = {0.15f, 0.8f, 0.0f, 0.0f};
        System.out.println("BEGIN_RESULT");
        for (int temperature = 0; temperature < temperatures.length; temperature++) {
            world.brightness = temperature == 3 ? 0 : 10;
            world.biome = Holder.direct(new Biome.BiomeBuilder().temperature(temperatures[temperature])
                .downfall(0.5f).hasPrecipitation(true)
                .specialEffects(new BiomeSpecialEffects.Builder().waterColor(0).build())
                .generationSettings(BiomeGenerationSettings.EMPTY).build());
            for (int snowHeight : temperature == 3 ? new int[] {0} : new int[] {0, 1, 8}) {
                world.rules.set(GameRules.MAX_SNOW_ACCUMULATION_HEIGHT, snowHeight, null);
                for (long seed : new long[] {0, 42}) {
                    for (String name : names) {
                        var block = BuiltInRegistries.BLOCK.getValue(Identifier.parse("minecraft:" + name));
                        var callback = block.getClass().getMethod("handlePrecipitation", BlockState.class,
                            Level.class, BlockPos.class, Biome.Precipitation.class);
                        if (callback.getDeclaringClass() != Block.class) throw new AssertionError("non-inert callback: " + name);
                        for (var state : block.getStateDefinition().getPossibleStates()) {
                            String variant;
                            if (name.equals("water") || name.equals("lava")) {
                                variant = state.getValue(LiquidBlock.LEVEL).toString();
                            } else if (name.equals("grass_block") || name.equals("mycelium") || name.equals("podzol")) {
                                variant = state.getValue(BlockStateProperties.SNOWY).toString();
                            } else if (name.endsWith("_leaves")) {
                                variant = state.getValue(LeavesBlock.DISTANCE) + "," + state.getValue(LeavesBlock.PERSISTENT)
                                    + "," + state.getValue(LeavesBlock.WATERLOGGED);
                            } else {
                                if (state.getValues().findAny().isPresent()) throw new AssertionError("unexpected properties: " + state);
                                variant = "-";
                            }
                            var random = RandomSource.create(seed);
                            randomField.set(world, random);
                            world.surface = state;
                            world.writes = 0;
                            world.tickPrecipitation(new BlockPos(8, 0, 8));
                            System.out.printf("R %d %d %d %s %s %d %d%n", temperature, snowHeight, seed,
                                name, variant, world.writes, random.nextInt());
                        }
                    }
                }
            }
        }
        world.brightness = 0;
        world.biome = Holder.direct(new Biome.BiomeBuilder().temperature(0.0f)
            .downfall(0.5f).hasPrecipitation(true)
            .specialEffects(new BiomeSpecialEffects.Builder().waterColor(0).build())
            .generationSettings(BiomeGenerationSettings.EMPTY).build());
        for (int mask = 0; mask < 4; mask++) {
            var tags = new java.util.ArrayList<net.minecraft.tags.TagKey<Block>>();
            if ((mask & 1) != 0) tags.add(BlockTags.SUPPORT_OVERRIDE_SNOW_LAYER);
            if ((mask & 2) != 0) tags.add(BlockTags.CANNOT_SUPPORT_SNOW_LAYER);
            for (var block : List.of(Blocks.WATER, Blocks.LAVA)) {
                bind.invoke(block.builtInRegistryHolder(), tags);
            }
            for (int snowHeight : new int[] {0, 1, 8}) {
                world.rules.set(GameRules.MAX_SNOW_ACCUMULATION_HEIGHT, snowHeight, null);
                for (long seed : new long[] {0, 42}) {
                    for (String name : new String[] {"water", "lava"}) {
                        var block = BuiltInRegistries.BLOCK.getValue(Identifier.parse("minecraft:" + name));
                        for (var state : block.getStateDefinition().getPossibleStates()) {
                            var random = RandomSource.create(seed);
                            randomField.set(world, random);
                            world.surface = state;
                            world.writes = 0;
                            world.tickPrecipitation(new BlockPos(8, 0, 8));
                            System.out.printf("S %d %d %d %s %d %d %d%n", mask, snowHeight, seed,
                                name, state.getValue(LiquidBlock.LEVEL), world.writes, random.nextInt());
                        }
                    }
                }
            }
        }
        world.surface = Blocks.STONE.defaultBlockState();
        for (int snowHeight = 0; snowHeight <= 8; snowHeight++) {
            world.rules.set(GameRules.MAX_SNOW_ACCUMULATION_HEIGHT, snowHeight, null);
            for (long seed : new long[] {0, 42}) {
                for (int layers = 1; layers <= 8; layers++) {
                    world.top = Blocks.SNOW.defaultBlockState().setValue(SnowLayerBlock.LAYERS, layers);
                    var random = RandomSource.create(seed);
                    randomField.set(world, random);
                    world.writes = 0;
                    world.entityQueries = 0;
                    world.tickPrecipitation(new BlockPos(8, 0, 8));
                    System.out.printf("C %d %d %d %d %d %d%n", snowHeight, seed, layers,
                        world.writes, world.entityQueries, random.nextInt());
                }
            }
        }
        System.out.println("END_RESULT");
    }
}
