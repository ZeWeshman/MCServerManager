package com.mcmanager.companion.forge;

import com.mcmanager.companion.CompanionMod;
import com.mcmanager.companion.Constants;
import net.minecraft.commands.CommandSourceStack;
import net.minecraft.server.MinecraftServer;
import net.minecraftforge.event.TickEvent;
import net.minecraftforge.event.server.ServerStartedEvent;
import net.minecraftforge.event.server.ServerStoppingEvent;
import net.minecraftforge.eventbus.api.SubscribeEvent;
import net.minecraftforge.common.MinecraftForge;
import net.minecraftforge.fml.common.Mod;

import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.stream.Collectors;

@Mod(Constants.MOD_ID)
public class CompanionModForge {
    public CompanionModForge() {
        MinecraftForge.EVENT_BUS.register(this);
    }

    @SubscribeEvent public void onServerStarted(ServerStartedEvent event) {
        MinecraftServer server = event.getServer();
        CompanionMod.onServerStarted(Path.of("").toAbsolutePath(), text -> requestCompletions(server, text));
    }
    @SubscribeEvent public void onServerTick(TickEvent.ServerTickEvent event) {
        if (event.phase == TickEvent.Phase.START) {
            CompanionMod.onServerTickStart();
        } else {
            MinecraftServer server = event.getServer();
            CompanionMod.onServerTickEnd(() -> server.getPlayerList().getPlayers().stream()
                    .map(p -> p.getGameProfile().getName()).collect(Collectors.toList()),
                    () -> server.getPlayerList().getMaxPlayers());
        }
    }
    @SubscribeEvent public void onServerStopping(ServerStoppingEvent event) { CompanionMod.onServerStopping(); }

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
