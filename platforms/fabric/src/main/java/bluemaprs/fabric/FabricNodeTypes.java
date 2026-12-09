package bluemaprs.fabric;

import bluemaprs.shim.commands.CommandBridge;
import com.mojang.brigadier.arguments.ArgumentType;
import com.mojang.brigadier.suggestion.SuggestionProvider;
import java.util.Collection;
import java.util.function.Predicate;
import net.fabricmc.fabric.api.permission.v1.PermissionPredicates;
import net.minecraft.commands.CommandSourceStack;
import net.minecraft.commands.arguments.StringArgument;
import net.minecraft.commands.suggestions.SuggestionProviders;
import net.minecraft.server.level.ServerPlayer;

/**
 * MC 26.4's command tree only takes vanilla/Fabric types: a {@code PermissionPredicates} requirement, vanilla's
 * {@code StringArgument} and a server-only suggestion provider (upstream 5.31 {@code FabricBrigadierAdapter}).
 */
final class FabricNodeTypes implements CommandBridge.NodeTypes<CommandSourceStack> {

    @Override
    public Predicate<CommandSourceStack> requirement(Collection<String> permissions) {
        return PermissionPredicates.custom(context -> permissions.stream().anyMatch(node -> FabricSender.check(context, node)),
                false);
    }

    @Override
    public ArgumentType<String> greedyString() {
        return StringArgument.greedyString();
    }

    @Override
    public SuggestionProvider<CommandSourceStack> suggestions(CommandBridge.Suggester suggester) {
        return SuggestionProviders.serverOnly((server, context, builder) -> {
            CommandSourceStack source = context.getSource().entity() instanceof ServerPlayer player
                    ? player.createCommandSourceStack()
                    : server.createCommandSourceStack();
            return suggester.suggest(new FabricSender(source), builder);
        });
    }

}
