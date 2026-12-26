package com.mcmanager.companion.neoforge;

import com.mcmanager.companion.CompanionMod;
import com.mcmanager.companion.Constants;
import net.neoforged.bus.api.IEventBus;
import net.neoforged.fml.common.Mod;
import net.neoforged.neoforge.common.NeoForge;
import net.neoforged.neoforge.event.server.ServerStartedEvent;
import net.neoforged.neoforge.event.server.ServerStoppingEvent;
import net.neoforged.neoforge.event.tick.ServerTickEvent;

/** Wires the four lifecycle hooks CompanionMod needs into NeoForge's game
 * event bus (server start/stop, plus tick start/end so MSPT can be timed
 * within a tick rather than across the throttle sleep between ticks).
 * All actual logic lives in common. */
@Mod(Constants.MOD_ID)
public class CompanionModNeoForge {

    public CompanionModNeoForge(IEventBus modEventBus) {
        NeoForge.EVENT_BUS.addListener(this::onServerStarted);
        NeoForge.EVENT_BUS.addListener(this::onServerTickStart);
        NeoForge.EVENT_BUS.addListener(this::onServerTickEnd);
        NeoForge.EVENT_BUS.addListener(this::onServerStopping);
    }

    private void onServerStarted(ServerStartedEvent event) {
        CompanionMod.onServerStarted(event.getServer());
    }

    private void onServerTickStart(ServerTickEvent.Pre event) {
        CompanionMod.onServerTickStart(event.getServer());
    }

    private void onServerTickEnd(ServerTickEvent.Post event) {
        CompanionMod.onServerTickEnd(event.getServer());
    }

    private void onServerStopping(ServerStoppingEvent event) {
        CompanionMod.onServerStopping(event.getServer());
    }
}
