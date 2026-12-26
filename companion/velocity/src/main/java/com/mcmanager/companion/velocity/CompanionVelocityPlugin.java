package com.mcmanager.companion.velocity;

import com.mcmanager.companion.Constants;
import com.mcmanager.companion.protocol.CompanionServer;
import com.velocitypowered.api.event.Subscribe;
import com.velocitypowered.api.event.connection.DisconnectEvent;
import com.velocitypowered.api.event.connection.PostLoginEvent;
import com.velocitypowered.api.event.proxy.ProxyInitializeEvent;
import com.velocitypowered.api.event.proxy.ProxyShutdownEvent;
import com.velocitypowered.api.plugin.Plugin;
import com.velocitypowered.api.proxy.ProxyServer;
import com.velocitypowered.api.scheduler.ScheduledTask;
import org.slf4j.Logger;

import javax.inject.Inject;
import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.TimeUnit;
import java.util.stream.Collectors;

@Plugin(id = "mcmanagercompanion", name = "MCManager Companion", version = Constants.VERSION,
        description = "Local companion bridge for MCServerManager", authors = {"MCServerManager"})
public final class CompanionVelocityPlugin {
    private final ProxyServer proxy;
    private final Logger logger;
    private CompanionServer companion;
    private ScheduledTask playerTask;

    @Inject
    public CompanionVelocityPlugin(ProxyServer proxy, Logger logger) {
        this.proxy = proxy;
        this.logger = logger;
    }

    @Subscribe
    public void onProxyInitialize(ProxyInitializeEvent event) {
        Path dataDirectory = Path.of(".").toAbsolutePath().normalize();
        companion = new CompanionServer(dataDirectory, text -> {
            boolean hadSlash = text.startsWith("/");
            String command = hadSlash ? text.substring(1) : text;
            return proxy.getCommandManager()
                    .offerBrigadierSuggestions(proxy.getConsoleCommandSource(), command)
                    .thenApply(result -> result.getList().stream()
                            .map(suggestion -> suggestion.apply(command))
                            .map(value -> hadSlash ? "/" + value : value)
                            .collect(Collectors.toList()));
        });
        companion.start();
        pushPlayers();
        playerTask = proxy.getScheduler().buildTask(this, this::pushPlayers)
                .repeat(1, TimeUnit.SECONDS).schedule();
        logger.info("MCManager Companion enabled for Velocity");
    }

    @Subscribe
    public void onPostLogin(PostLoginEvent event) { pushPlayers(); }

    @Subscribe
    public void onDisconnect(DisconnectEvent event) { pushPlayers(); }

    @Subscribe
    public void onProxyShutdown(ProxyShutdownEvent event) {
        if (playerTask != null) playerTask.cancel();
        if (companion != null) {
            companion.stop();
            companion = null;
        }
    }

    private void pushPlayers() {
        CompanionServer current = companion;
        if (current == null) return;
        List<String> names = proxy.getAllPlayers().stream()
                .map(player -> player.getUsername()).collect(Collectors.toList());
        current.pushPlayers(names, proxy.getConfiguration().getShowMaxPlayers());
    }
}
