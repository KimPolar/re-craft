import java.lang.reflect.Field;
import java.lang.reflect.Proxy;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.Map;
import java.util.Optional;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Vec3i;
import net.minecraft.nbt.NbtIo;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.Rotation;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.structure.BoundingBox;
import net.minecraft.world.level.levelgen.structure.pieces.StructurePieceSerializationContext;
import net.minecraft.world.level.levelgen.structure.structures.OceanRuinPieces.OceanRuinPiece;
import net.minecraft.world.level.levelgen.structure.structures.OceanRuinStructure;
import net.minecraft.world.level.levelgen.structure.templatesystem.StructureTemplate;
import net.minecraft.world.level.levelgen.structure.templatesystem.StructureTemplateManager;
import net.minecraft.world.level.material.Fluids;

public class SavedOceanRuinHeightOracle {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Field unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var manager = (StructureTemplateManager)((sun.misc.Unsafe)unsafeField.get(null))
            .allocateInstance(StructureTemplateManager.class);
        var template = new StructureTemplate();
        var sizeField = StructureTemplate.class.getDeclaredField("size");
        sizeField.setAccessible(true);
        var id = Identifier.withDefaultNamespace("underwater_ruin/warm_1");
        var repository = StructureTemplateManager.class.getDeclaredField("structureRepository");
        repository.setAccessible(true);
        repository.set(manager, new HashMap<>(Map.of(id, Optional.of(template))));
        var context = new StructurePieceSerializationContext(null, null, manager);
        int[][] sizes = {{7, 4, 5}, {16, 3, 9}};
        int[] heights = {53, 120, 90};
        for (int i = 0; i < 32; i++) {
            var size = sizes[(i / 16) % sizes.length];
            sizeField.set(template, new Vec3i(size[0], size[1], size[2]));
            int chunkX = i % 2 == 0 ? -2 : 3;
            int chunkZ = i % 2 == 0 ? 3 : -4;
            var piece = new OceanRuinPiece(manager, id,
                new BlockPos(chunkX * 16, 90, chunkZ * 16), Rotation.values()[i % 4],
                0.7f, OceanRuinStructure.Type.values()[(i / 4) % 2], (i / 8) % 2 != 0);
            int[] height = {90};
            var world = (WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                new Class<?>[]{WorldGenLevel.class}, (proxy, method, values) -> switch (method.getName()) {
                    case "getHeight" -> {
                        if (values[0] != Heightmap.Types.OCEAN_FLOOR_WG)
                            throw new AssertionError("wrong heightmap");
                        yield height[0];
                    }
                    case "getBlockState" -> Blocks.STONE.defaultBlockState();
                    case "getFluidState" -> Fluids.EMPTY.defaultFluidState();
                    case "getMinY" -> -64;
                    default -> throw new AssertionError("unexpected world call " + method);
                });
            var clip = new BoundingBox(-100000, -1000, -100000, 100000, 1000, 100000);
            var random = RandomSource.create(9001L + i);
            NbtIo.write(piece.createTag(context), Path.of(args[0], "before-" + i + ".nbt"));
            for (int step = 0; step < heights.length; step++) {
                height[0] = heights[step];
                piece.postProcess(world, null, null, random, clip, new ChunkPos(chunkX, chunkZ), BlockPos.ZERO);
                var saved = piece.createTag(context);
                NbtIo.write(saved, Path.of(args[0], "step-" + i + "-" + step + ".nbt"));
                if (!OceanRuinPiece.create(manager, saved).createTag(context).equals(saved))
                    throw new AssertionError("Java reload changed ocean piece " + i + " step " + step);
            }
        }
    }
}
