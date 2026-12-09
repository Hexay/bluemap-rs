package bluemaprs.fabric;

import bluemaprs.shim.commands.CommandBridge;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.mojang.serialization.JsonOps;
import net.fabricmc.fabric.api.permission.v1.PermissionContextOwner;
import net.minecraft.commands.CommandSourceStack;
import net.minecraft.network.chat.ComponentSerialization;
import net.minecraft.resources.Identifier;
import net.minecraft.server.permissions.PermissionLevel;
import net.minecraft.world.phys.Vec3;

/**
 * A Fabric command source for {@link CommandBridge} (upstream {@code FabricCommandSource}): permission nodes through
 * fabric-api's permission API, falling back to the moderator op level.
 */
record FabricSender(CommandSourceStack source) implements CommandBridge.Sender {

    private static final PermissionLevel DEFAULT_LEVEL = PermissionLevel.MODERATORS;

    static boolean check(PermissionContextOwner owner, String node) {
        return owner.checkPermission(toIdentifier(node), DEFAULT_LEVEL);
    }

    // upstream's FabricBrigadierAdapter.toIdentifier: the first node is the namespace, "bluemap.status" -> bluemap:status
    private static Identifier toIdentifier(String node) {
        int dot = node.indexOf('.');
        if (dot == -1) return Identifier.fromNamespaceAndPath(node, "use");
        return Identifier.fromNamespaceAndPath(node.substring(0, dot), node.substring(dot + 1));
    }

    @Override
    public String kind() {
        return console() ? "console" : source.isPlayer() ? "player" : "other";
    }

    @Override
    public String name() {
        return source.getTextName();
    }

    @Override
    public String world() {
        return console() || source.getLevel() == null ? null : FabricPlatform.worldId(source.getLevel());
    }

    @Override
    public double[] position() {
        Vec3 pos = console() ? null : source.getPosition();
        return pos == null ? null : new double[] {pos.x, pos.y, pos.z};
    }

    @Override
    public boolean hasPermission(String node) {
        return check(source, node);
    }

    @Override
    public void send(JsonElement component) {
        source.sendSystemMessage(ComponentSerialization.CODEC.parse(JsonOps.INSTANCE, padded(component)).getOrThrow());
    }

    private boolean console() {
        return !source.isPlayer() && source.getTextName().equals("Server");
    }

    // upstream's FabricCommandSource frames multi-line messages with a newline before and after
    private static JsonElement padded(JsonElement component) {
        if (!component.toString().contains("\\n")) return component;
        JsonArray extra = new JsonArray();
        extra.add(component);
        extra.add("\n");
        JsonObject framed = new JsonObject();
        framed.addProperty("text", "\n");
        framed.add("extra", extra);
        return framed;
    }

}
