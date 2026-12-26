package com.mcmanager.companion.bukkit;

import com.mcmanager.companion.protocol.CompanionServer;
import org.bukkit.Bukkit;
import org.bukkit.command.CommandMap;
import org.bukkit.command.ConsoleCommandSender;
import org.bukkit.entity.Player;
import org.bukkit.event.EventHandler;
import org.bukkit.event.Listener;
import org.bukkit.event.player.PlayerJoinEvent;
import org.bukkit.event.player.PlayerQuitEvent;
import org.bukkit.plugin.java.JavaPlugin;

import java.lang.reflect.Method;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.stream.Collectors;

public final class CompanionBukkitPlugin extends JavaPlugin implements Listener {
    private CompanionServer companion;

    @Override
    public void onEnable() {
        companion = new CompanionServer(Path.of(".").toAbsolutePath().normalize(), this::complete);
        companion.start();
        getServer().getPluginManager().registerEvents(this, this);
        pushPlayers();
        getServer().getScheduler().runTaskTimer(this, this::pushPlayers, 20L, 20L);
        getLogger().info("MCManager Companion enabled for Bukkit-compatible servers");
    }

    @Override
    public void onDisable() {
        if (companion != null) {
            companion.stop();
            companion = null;
        }
    }

    @EventHandler
    public void onJoin(PlayerJoinEvent event) { pushPlayers(); }

    @EventHandler
    public void onQuit(PlayerQuitEvent event) { pushPlayers(); }

    private void pushPlayers() {
        CompanionServer current = companion;
        if (current == null) return;
        List<String> names = Bukkit.getOnlinePlayers().stream()
                .map(Player::getName).collect(Collectors.toList());
        current.pushPlayers(names, Bukkit.getMaxPlayers());
    }

    private CompletableFuture<List<String>> complete(String text) {
        CompletableFuture<List<String>> result = new CompletableFuture<>();
        if (!Bukkit.isPrimaryThread()) {
            Bukkit.getScheduler().runTask(this, () -> result.complete(completeOnMainThread(text)));
        } else {
            result.complete(completeOnMainThread(text));
        }
        return result;
    }

    private List<String> completeOnMainThread(String text) {
        try {
            Object server = Bukkit.getServer();
            Method getter = server.getClass().getMethod("getCommandMap");
            CommandMap commandMap = (CommandMap) getter.invoke(server);
            ConsoleCommandSender sender = Bukkit.getConsoleSender();
            List<String> suggestions = commandMap.tabComplete(sender, text);
            if (suggestions == null || suggestions.isEmpty()) return List.of();
            int lastSpace = text.lastIndexOf(' ');
            String prefix = lastSpace >= 0 ? text.substring(0, lastSpace + 1) : (text.startsWith("/") ? "/" : "");
            List<String> fullSuggestions = new ArrayList<>(suggestions.size());
            for (String suggestion : suggestions) fullSuggestions.add(prefix + suggestion);
            return fullSuggestions;
        } catch (ReflectiveOperationException | RuntimeException exception) {
            getLogger().fine("Could not obtain Bukkit command completions: " + exception.getMessage());
            return List.of();
        }
    }
}
