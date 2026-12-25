import java.util.*; import java.util.stream.*; import java.net.http.*; import java.util.concurrent.*;
public class Hello {
    public static void main(String[] a) throws Exception {
        try (var pool = Executors.newVirtualThreadPerTaskExecutor()) {
            var f = IntStream.range(0, 1000).mapToObj(i -> pool.submit(() -> { Thread.sleep(5); return i; })).toList();
            int sum = 0; for (var x : f) sum += x.get();
            var p = new ProcessBuilder("echo", "child").start();
            System.out.println("java " + Runtime.version() + " " + sum + " " + new String(p.getInputStream().readAllBytes()).trim() + " " + Collections.list(java.net.NetworkInterface.getNetworkInterfaces()).stream().map(n -> n.getName()).toList());
        }
    }
}
