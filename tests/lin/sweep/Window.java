import javax.swing.*; import java.awt.*;
public class Window {
    public static void main(String[] a) {
        SwingUtilities.invokeLater(() -> {
            JFrame f = new JFrame("Java Swing"); f.setDefaultCloseOperation(JFrame.EXIT_ON_CLOSE);
            JMenuBar b = new JMenuBar(); JMenu m = new JMenu("File"); m.add(new JMenuItem("Open")); b.add(m); f.setJMenuBar(b);
            JLabel l = new JLabel("Hello from Java " + Runtime.version().feature(), SwingConstants.CENTER); l.setFont(l.getFont().deriveFont(28f));
            f.add(l); f.add(new JTextField("text"), BorderLayout.SOUTH); f.setSize(520, 300); f.setVisible(true);
        });
    }
}
