package com.mcmanager.companion.fabric;

import com.mcmanager.companion.CompanionMod;
import net.fabricmc.api.DedicatedServerModInitializer;
import net.fabricmc.fabric.api.event.lifecycle.v1.ServerLifecycleEvents;
import net.fabricmc.fabric.api.event.lifecycle.v1.ServerTickEvents;

/** Server-only entrypoint: wires the four lifecycle hooks CompanionMod
 * needs into Fabric's events (server start/stop, plus tick start/end so
 * MSPT can be timed within a tick rather than across the throttle sleep
 * between ticks). All actual logic lives in common. */
public class CompanionModFabric implements DedicatedServerModInitializer {

    @Override
    public void onInitializeServer() {
        ServerLifecycleEvents.SERVER_STARTED.register(CompanionMod::onServerStarted);
        ServerTickEvents.START_SERVER_TICK.register(CompanionMod::onServerTickStart);
        ServerTickEvents.END_SERVER_TICK.register(CompanionMod::onServerTickEnd);
        ServerLifecycleEvents.SERVER_STOPPING.register(CompanionMod::onServerStopping);
    }
}
