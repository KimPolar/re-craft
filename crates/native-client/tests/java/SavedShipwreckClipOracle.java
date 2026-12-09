import java.lang.reflect.Field;
import java.io.PrintWriter;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Vec3i;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.StructureManager;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Rotation;
import net.minecraft.world.level.chunk.ChunkGenerator;
import net.minecraft.world.level.levelgen.structure.BoundingBox;
import net.minecraft.world.level.levelgen.structure.Structure;
import net.minecraft.world.level.levelgen.structure.StructureStart;
import net.minecraft.world.level.levelgen.structure.pieces.PiecesContainer;
import net.minecraft.world.level.levelgen.structure.structures.ShipwreckPieces.ShipwreckPiece;
import net.minecraft.world.level.levelgen.structure.templatesystem.StructureTemplate;
import net.minecraft.world.level.levelgen.structure.templatesystem.StructureTemplateManager;

public class SavedShipwreckClipOracle {
    static final class RecordingPiece extends ShipwreckPiece {
        int calls;

        RecordingPiece(StructureTemplateManager manager, Identifier template, BlockPos origin, Rotation rotation) {
            super(manager, template, origin, rotation, false);
        }

        @Override
        public void postProcess(WorldGenLevel world, StructureManager structures, ChunkGenerator generator,
                RandomSource random, BoundingBox clip, ChunkPos chunk, BlockPos reference) {
            calls++;
            random.nextInt(17);
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Field unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var manager = (StructureTemplateManager)((sun.misc.Unsafe)unsafeField.get(null))
            .allocateInstance(StructureTemplateManager.class);
        var template = new StructureTemplate();
        var size = StructureTemplate.class.getDeclaredField("size");
        size.setAccessible(true);
        size.set(template, new Vec3i(7, 4, 5));
        var id = Identifier.withDefaultNamespace("shipwreck/with_mast");
        var repository = StructureTemplateManager.class.getDeclaredField("structureRepository");
        repository.setAccessible(true);
        repository.set(manager, new HashMap<>(Map.of(id, Optional.of(template))));
        Structure structure = VanillaRegistries.createWorldLookup().lookupOrThrow(Registries.STRUCTURE)
            .getOrThrow(ResourceKey.create(Registries.STRUCTURE, Identifier.parse("minecraft:shipwreck"))).value();
        int[][] origins = {{-33,-33}, {-17,-1}, {-16,0}, {-1,15}, {0,0}, {15,31}, {16,16}, {31,-17}};
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[0]), StandardCharsets.UTF_8))) {
            out.println("BEGIN_RESULT");
            for (var rotation : Rotation.values()) for (var origin : origins) {
                for (int x = -3; x <= 2; x++) for (int z = -3; z <= 2; z++) {
                    var piece = new RecordingPiece(manager, id, new BlockPos(origin[0], 64, origin[1]), rotation);
                    var start = new StructureStart(structure, new ChunkPos(0, 0), 0, new PiecesContainer(List.of(piece)));
                    var random = RandomSource.create(12345L);
                    var expected = RandomSource.create(12345L);
                    var clip = new BoundingBox(x * 16, -64, z * 16, x * 16 + 15, 319, z * 16 + 15);
                    start.placeInChunk(null, null, null, random, clip, new ChunkPos(x, z));
                    if (piece.calls == 1) expected.nextInt(17);
                    if (piece.calls > 1 || random.nextInt() != expected.nextInt())
                        throw new AssertionError("shipwreck consumed unexpected randomness");
                    out.printf("C %d %d %s %d %d %d%n", origin[0], origin[1], rotation, x, z, piece.calls);
                }
            }
            out.println("END_RESULT");
        }
    }
}
