package com.mcmanager.companion.protocol;

/**
 * Measures tick execution time (MSPT) and actual tick frequency (TPS) from
 * server tick lifecycle timestamps. These are deliberately separate: MSPT
 * measures work inside a tick, while TPS measures the time between tick starts
 * and therefore includes the server's target tick interval / throttle wait.
 */
public class TickTimer {

    private static final int WINDOW = 100;
    private final long[] msptSamples = new long[WINDOW];
    private final long[] tickIntervalSamples = new long[WINDOW];
    private int msptIndex = 0;
    private int msptFilled = 0;
    private int intervalIndex = 0;
    private int intervalFilled = 0;
    private long tickStartNanos = -1;
    private long previousTickStartNanos = -1;

    /** Clear samples when a server instance starts or stops. */
    public synchronized void reset() {
        msptIndex = 0;
        msptFilled = 0;
        intervalIndex = 0;
        intervalFilled = 0;
        tickStartNanos = -1;
        previousTickStartNanos = -1;
    }

    /** Call once per tick, right as the tick begins. */
    public synchronized void startTick() {
        long now = System.nanoTime();
        if (previousTickStartNanos >= 0) {
            tickIntervalSamples[intervalIndex] = now - previousTickStartNanos;
            intervalIndex = (intervalIndex + 1) % WINDOW;
            if (intervalFilled < WINDOW) {
                intervalFilled++;
            }
        }
        previousTickStartNanos = now;
        tickStartNanos = now;
    }

    /** Call once per tick, right as the tick ends (after startTick() for the same tick). */
    public synchronized void endTick() {
        if (tickStartNanos < 0) {
            return;
        }
        msptSamples[msptIndex] = System.nanoTime() - tickStartNanos;
        msptIndex = (msptIndex + 1) % WINDOW;
        if (msptFilled < WINDOW) {
            msptFilled++;
        }
        tickStartNanos = -1;
    }

    public synchronized double getMspt() {
        if (msptFilled == 0) {
            return 0.0;
        }
        long sum = 0;
        for (int i = 0; i < msptFilled; i++) {
            sum += msptSamples[i];
        }
        return (sum / (double) msptFilled) / 1_000_000.0;
    }

    public synchronized double getTps() {
        if (intervalFilled == 0) {
            return 0.0;
        }
        long sum = 0;
        for (int i = 0; i < intervalFilled; i++) {
            sum += tickIntervalSamples[i];
        }
        double averageIntervalMs = (sum / (double) intervalFilled) / 1_000_000.0;
        return averageIntervalMs <= 0.0 ? 0.0 : 1000.0 / averageIntervalMs;
    }
}
