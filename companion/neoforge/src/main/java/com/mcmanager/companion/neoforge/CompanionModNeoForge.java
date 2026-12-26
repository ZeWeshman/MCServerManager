package com.mcmanager.companion.neoforge;

import com.mcmanager.companion.CompanionMod;
import com.mcmanager.companion.Constants;
import net.minecraft.commands.CommandSourceStack;
import net.minecraft.server.MinecraftServer;
import net.neoforged.bus.api.IEventBus;
import net.neoforged.fml.common.Mod;
import net.neoforged.neoforge.common.NeoForge;
import net.neoforged.neoforge.event.server.ServerStartedEvent;
import net.neoforged.neoforge.event.server.ServerStoppingEvent;
import net.neoforged.neoforge.event.tick.ServerTickEvent;

import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.stream.Collectors;

@Mod(Constants.MOD_ID)
public class CompanionModNeoForge {
    public CompanionModNeoForge(IEventBus modEventBus) {
        NeoForge.EVENT_BUS.addListener(this::onServerStarted);
        NeoForge.EVENT_BUS.addListener(this::onServerTickStart);
        NeoForge.EVENT_BUS.addListener(this::onServerTickEnd);
        NeoForge.EVENT_BUS.addListener(this::onServerStopping);
    }
    private void onServerStarted(ServerStartedEvent event) {
        MinecraftServer server = event.getServer();
        CompanionMod.onServerStarted(Path.of("").toAbsolutePath(), text -> requestCompletions(server, text));
    }
    private void onServerTickStart(ServerTickEvent.Pre event) { CompanionMod.onServerTickStart(); }
    private void onServerTickEnd(ServerTickEvent.Post event) {
        MinecraftServer server = event.getServer();
        CompanionMod.onServerTickEnd(() -> server.getPlayerList().getPlayers().stream()
                .map(p -> p.getGameProfile().getName()).collect(Collectors.toList()),
                () -> server.getPlayerList().getMaxPlayers());
    }
    private void onServerStopping(ServerStoppingEvent event) { CompanionMod.onServerStopping(); }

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
            } catch (Exception e) { result.complete(List.of()); }
        });
        return result;
    }
}
