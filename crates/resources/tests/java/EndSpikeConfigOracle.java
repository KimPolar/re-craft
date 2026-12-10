import com.google.gson.JsonParser;
import com.mojang.serialization.JsonOps;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.levelgen.feature.EndSpikeFeature;

public class EndSpikeConfigOracle {
    public static void main(String[] args) {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        String[] cases = {
            "{\"spikes\":[]}",
            "{\"spikes\":[{}]}",
            "{\"spikes\":[{\"centerX\":-17,\"centerZ\":16,\"radius\":4,\"height\":99,\"guarded\":true},{}],\"crystal_invulnerable\":true,\"crystal_beam_target\":[-1,100,15]}",
            "{\"spikes\":[],\"crystal_invulnerable\":false,\"crystal_beam_target\":[0,0,0],\"extra\":1}",
            "{}",
            "{\"spikes\":\"invalid\"}",
            "{\"spikes\":[{\"radius\":\"invalid\"}]}",
            "{\"spikes\":[],\"crystal_invulnerable\":\"invalid\"}",
            "{\"spikes\":[],\"crystal_beam_target\":[1,2]}",
            "{\"spikes\":[{\"centerX\":2147483648}]}"
        };
        for (int i = 0; i < cases.length; i++) {
            var result = EndSpikeFeature.CODEC.codec().parse(JsonOps.INSTANCE, JsonParser.parseString(cases[i])).result();
            out.printf("C %d %s%n", i, result.isPresent());
            if (result.isEmpty()) continue;
            var feature = result.orElseThrow();
            var beam = feature.crystalBeamTarget().map(p -> p.getX() + "," + p.getY() + "," + p.getZ()).orElse("none");
            out.printf("F %s %s %d%n", feature.crystalInvulnerable(), beam, feature.spikes().size());
            for (var spike : feature.spikes())
                out.printf("S %d %d %d %d %s%n", spike.getCenterX(), spike.getCenterZ(),
                    spike.getRadius(), spike.getHeight(), spike.isGuarded());
        }
    }
}
