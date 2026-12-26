package com.mcmanager.companion.protocol;

import com.google.gson.Gson;
import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.mcmanager.companion.Constants;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.io.PrintWriter;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.function.Function;

/**
 * A loopback-only TCP socket that streams optional telemetry/player data to, and answers
 * command-completion requests from, the MCServerManager companion client.
 *
 * Nothing here is loader-specific - it only needs the server's working
 * directory (to place the port file next to the world, where the manager
 * already knows to look, since it already tracks each server's cwd) and a
 * callback for turning partial command text into suggestions.
 *
 * Never touches network beyond 127.0.0.1: bound explicitly to the loopback
 * address, so nothing outside the local machine can ever reach it.
 */
public class CompanionServer {

    public static final String PORT_FILE_NAME = ".mcmanager-companion-port";

    private final Gson gson = new Gson();
    private final Path portFile;
    private final Function<String, CompletableFuture<List<String>>> autocompleteHandler;

    private ServerSocket serverSocket;
    private ExecutorService executor;
    private final List<ClientHandler> clients = new CopyOnWriteArrayList<>();
    private volatile boolean running = false;

    public CompanionServer(Path serverDirectory, Function<String, CompletableFuture<List<String>>> autocompleteHandler) {
        this.portFile = serverDirectory.resolve(PORT_FILE_NAME);
        this.autocompleteHandler = autocompleteHandler;
    }

    public synchronized void start() {
        if (running) {
            return;
        }
        try {
            // Explicitly IPv4 loopback, not InetAddress.getLoopbackAddress():
            // that resolves to the IPv6 loopback (::1) on some JVM/OS
            // combinations, which the Python client (which connects to
            // 127.0.0.1 specifically) would then never be able to reach.
            serverSocket = new ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"));
            Files.writeString(portFile, String.valueOf(serverSocket.getLocalPort()));
            running = true;
            executor = Executors.newCachedThreadPool(r -> {
                Thread t = new Thread(r, "mcmanager-companion");
                t.setDaemon(true);
                return t;
            });
            executor.submit(this::acceptLoop);
            Constants.LOG.info("Companion socket listening on 127.0.0.1:" + serverSocket.getLocalPort());
        } catch (IOException e) {
            Constants.LOG.log(java.util.logging.Level.SEVERE, "Failed to start companion socket; companion features will be unavailable", e);
        }
    }

    public synchronized void stop() {
        running = false;
        for (ClientHandler client : clients) {
            client.close();
        }
        clients.clear();
        try {
            if (serverSocket != null) {
                serverSocket.close();
            }
        } catch (IOException ignored) {
        }
        if (executor != null) {
            executor.shutdownNow();
        }
        try {
            Files.deleteIfExists(portFile);
        } catch (IOException ignored) {
        }
    }

    private void acceptLoop() {
        while (running) {
            try {
                Socket socket = serverSocket.accept();
                ClientHandler handler = new ClientHandler(socket);
                clients.add(handler);
                executor.submit(handler::readLoop);
            } catch (IOException e) {
                if (running) {
                    Constants.LOG.log(java.util.logging.Level.WARNING, "Companion socket accept failed", e);
                }
            }
        }
    }

    public void pushTick(double mspt, double tps) {
        if (clients.isEmpty()) {
            return; // don't bother building JSON nobody's listening for
        }
        JsonObject msg = new JsonObject();
        msg.addProperty("type", "tick");
        msg.addProperty("mspt", mspt);
        msg.addProperty("tps", tps);
        broadcast(msg);
    }

    public void pushPlayers(List<String> online, int max) {
        if (clients.isEmpty()) {
            return;
        }
        JsonObject msg = new JsonObject();
        msg.addProperty("type", "players");
        JsonArray arr = new JsonArray();
        online.forEach(arr::add);
        msg.add("online", arr);
        msg.addProperty("count", online.size());
        msg.addProperty("max", max);
        broadcast(msg);
    }

    private void broadcast(JsonObject msg) {
        String line = gson.toJson(msg);
        for (ClientHandler client : clients) {
            client.send(line);
        }
    }

    private class ClientHandler {
        private final Socket socket;
        private volatile PrintWriter writer;

        ClientHandler(Socket socket) {
            this.socket = socket;
        }

        void readLoop() {
            try {
                writer = new PrintWriter(new OutputStreamWriter(socket.getOutputStream(), StandardCharsets.UTF_8), false);

                JsonObject hello = new JsonObject();
                hello.addProperty("type", "hello");
                hello.addProperty("mod_id", Constants.MOD_ID);
                hello.addProperty("mod_version", Constants.VERSION);
                send(gson.toJson(hello));

                BufferedReader reader = new BufferedReader(new InputStreamReader(socket.getInputStream(), StandardCharsets.UTF_8));
                String line;
                while ((line = reader.readLine()) != null) {
                    handleLine(line);
                }
            } catch (IOException ignored) {
                // client disconnected - nothing to do, cleaned up in finally
            } finally {
                close();
                clients.remove(this);
            }
        }

        private void handleLine(String line) {
            JsonObject request;
            try {
                request = JsonParser.parseString(line).getAsJsonObject();
            } catch (Exception e) {
                return; // ignore malformed input rather than killing the connection over it
            }

            String type = request.has("type") ? request.get("type").getAsString() : "";
            if (!"complete_request".equals(type)) {
                return;
            }

            String id = request.has("id") ? request.get("id").getAsString() : "";
            String text = request.has("text") ? request.get("text").getAsString() : "";

            autocompleteHandler.apply(text).thenAccept(suggestions -> {
                JsonObject response = new JsonObject();
                response.addProperty("type", "complete_response");
                response.addProperty("id", id);
                JsonArray arr = new JsonArray();
                suggestions.forEach(arr::add);
                response.add("suggestions", arr);
                send(gson.toJson(response));
            });
        }

        synchronized void send(String line) {
            PrintWriter w = writer;
            if (w == null) {
                return;
            }
            w.println(line);
            w.flush();
        }

        void close() {
            try {
                socket.close();
            } catch (IOException ignored) {
            }
        }
    }
}
