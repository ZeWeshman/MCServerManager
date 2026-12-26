package com.mcmanager.companion.fabric;

import com.mcmanager.companion.CompanionMod;
import net.fabricmc.api.DedicatedServerModInitializer;
import net.fabricmc.fabric.api.event.lifecycle.v1.ServerLifecycleEvents;
import net.fabricmc.fabric.api.event.lifecycle.v1.ServerTickEvents;
import net.minecraft.commands.CommandSourceStack;
import net.minecraft.server.MinecraftServer;

import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.stream.Collectors;

public class CompanionModFabric implements DedicatedServerModInitializer {
    @Override public void onInitializeServer() {
        ServerLifecycleEvents.SERVER_STARTED.register(server -> CompanionMod.onServerStarted(
                Path.of("").toAbsolutePath(), text -> requestCompletions(server, text)));
        ServerTickEvents.START_SERVER_TICK.register(server -> CompanionMod.onServerTickStart());
        ServerTickEvents.END_SERVER_TICK.register(server -> CompanionMod.onServerTickEnd(
                () -> server.getPlayerList().getPlayers().stream()
                        .map(p -> p.getGameProfile().name()).collect(Collectors.toList()),
                () -> server.getPlayerList().getMaxPlayers()));
        ServerLifecycleEvents.SERVER_STOPPING.register(server -> CompanionMod.onServerStopping());
    }

    private static CompletableFuture<List<String>> requestCompletions(MinecraftServer server, String text) {
        CompletableFuture<List<String>> result = new CompletableFuture<>();
        server.execute(() -> {
            try {
                boolean hadSlash = text.startsWith("/");
                String command = hadSlash ? text.substring(1) : text;
                CommandSourceStack source = server.createCommandSourceStack();
                var parsed = server.getCommands().getDispatcher().parse(command, source);
                server.getCommands().getDispatcher().getCompletionSuggestions(parsed).thenAccept(suggestions ->
                        result.complete(suggestions.getList().stream().map(s -> s.apply(command))
                                .map(value -> hadSlash ? "/" + value : value).collect(Collectors.toList())));
            } catch (Exception e) {
                result.complete(List.of());
            }
        });
        return result;
    }
}
