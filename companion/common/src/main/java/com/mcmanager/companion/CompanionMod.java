package com.mcmanager.companion;

import com.mcmanager.companion.protocol.CompanionServer;
import com.mcmanager.companion.protocol.TickTimer;
import com.mojang.brigadier.ParseResults;
import net.minecraft.commands.CommandSourceStack;
import net.minecraft.server.MinecraftServer;

import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.stream.Collectors;

/**
 * Loader-agnostic glue: each loader-specific project just calls these three
 * methods from its own lifecycle events. Everything that actually touches
 * game state lives here, operating only on vanilla's MinecraftServer/
 * Commands/Brigadier classes - none of which are loader-specific.
 */
public final class CompanionMod {

    private static final TickTimer TICK_TIMER = new TickTimer();
    private static final int PLAYER_PUSH_INTERVAL_TICKS = 20; // every 20 server ticks

    private static CompanionServer companionServer;
    private static int tickCounter = 0;

    private CompanionMod() {
    }

    public static void onServerStarted(MinecraftServer server) {
        TICK_TIMER.reset();
        tickCounter = 0;
        // The manager always launches the server process with its cwd set to
        // this exact directory, so the current working directory is a
        // reliable way to find "the server's own folder" without depending
        // on any Minecraft-internal directory-lookup method.
        Path serverDir = Path.of("").toAbsolutePath();
        companionServer = new CompanionServer(serverDir, text -> requestCompletions(server, text));
        companionServer.start();
    }

    /** Call from the loader's tick-start event, before any tick logic runs. */
    public static void onServerTickStart(MinecraftServer server) {
        TICK_TIMER.startTick();
    }

    /** Call from the loader's tick-end event, after all tick logic has run. */
    public static void onServerTickEnd(MinecraftServer server) {
        TICK_TIMER.endTick();
        if (companionServer == null) {
            return;
        }

        companionServer.pushTick(TICK_TIMER.getMspt(), TICK_TIMER.getTps());

        tickCounter++;
        if (tickCounter >= PLAYER_PUSH_INTERVAL_TICKS) {
            tickCounter = 0;
            List<String> names = server.getPlayerList().getPlayers().stream()
                    .map(p -> p.getGameProfile().getName())
                    .collect(Collectors.toList());
            companionServer.pushPlayers(names, server.getPlayerList().getMaxPlayers());
        }
    }

    public static void onServerStopping(MinecraftServer server) {
        TICK_TIMER.reset();
        if (companionServer != null) {
            companionServer.stop();
            companionServer = null;
        }
    }

    private static CompletableFuture<List<String>> requestCompletions(MinecraftServer server, String text) {
        CompletableFuture<List<String>> result = new CompletableFuture<>();
        // Suggestion providers can touch world/registry state, so this has
        // to run on the main server thread, not the socket-reader thread.
        server.execute(() -> {
            try {
                boolean hadSlash = text.startsWith("/");
                String command = hadSlash ? text.substring(1) : text;
                CommandSourceStack source = server.createCommandSourceStack();
                ParseResults<CommandSourceStack> parsed = server.getCommands().getDispatcher().parse(command, source);
                server.getCommands().getDispatcher().getCompletionSuggestions(parsed).thenAccept(suggestions -> {
                    // Apply each suggestion to the SAME string that was
                    // parsed (the slash-stripped `command`), not the
                    // original `text` - the suggestion's replacement range
                    // is indexed against whatever was actually parsed, so
                    // applying it to a different-length string shifts
                    // everything by one character. Re-add the slash after,
                    // if the request had one.
                    List<String> texts = suggestions.getList().stream()
                            .map(s -> s.apply(command))
                            .map(applied -> hadSlash ? "/" + applied : applied)
                            .collect(Collectors.toList());
                    result.complete(texts);
                });
            } catch (Exception e) {
                Constants.LOG.debug("Autocomplete request failed for '{}'", text, e);
                result.complete(List.of());
            }
        });
        return result;
    }
}
