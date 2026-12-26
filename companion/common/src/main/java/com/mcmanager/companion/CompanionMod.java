package com.mcmanager.companion;

import com.mcmanager.companion.protocol.CompanionServer;
import com.mcmanager.companion.protocol.TickTimer;

import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.function.Function;
import java.util.function.IntSupplier;
import java.util.function.Supplier;

/** Loader-independent runtime. Loader adapters pass game data through callbacks. */
public final class CompanionMod {
    private static final TickTimer TICK_TIMER = new TickTimer();
    private static final int PLAYER_PUSH_INTERVAL_TICKS = 20;
    private static CompanionServer companionServer;
    private static int tickCounter;

    private CompanionMod() {}

    public static synchronized void onServerStarted(
            Path serverDirectory,
            Function<String, CompletableFuture<List<String>>> autocompleteHandler) {
        TICK_TIMER.reset();
        tickCounter = 0;
        if (companionServer != null) companionServer.stop();
        companionServer = new CompanionServer(serverDirectory, autocompleteHandler);
        companionServer.start();
    }

    public static void onServerTickStart() {
        TICK_TIMER.startTick();
    }

    public static void onServerTickEnd(Supplier<List<String>> playerNames, IntSupplier maxPlayers) {
        TICK_TIMER.endTick();
        CompanionServer current = companionServer;
        if (current == null) return;
        current.pushTick(TICK_TIMER.getMspt(), TICK_TIMER.getTps());
        if (++tickCounter >= PLAYER_PUSH_INTERVAL_TICKS) {
            tickCounter = 0;
            current.pushPlayers(playerNames.get(), maxPlayers.getAsInt());
        }
    }

    public static synchronized void onServerStopping() {
        TICK_TIMER.reset();
        tickCounter = 0;
        if (companionServer != null) {
            companionServer.stop();
            companionServer = null;
        }
    }
}
