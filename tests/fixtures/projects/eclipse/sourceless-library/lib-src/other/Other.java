package other;
import lib.*;
public class Other implements Shape<Integer> { Box<Integer> b = new Box<>(3); public Integer get() { return b.get(); } public void put(Integer v) { b.put(v); } public void area(int a, String... n) { b.area(a, n); }
  Box<String> s; static Runnable run(Box<String> x) { return () -> x.put("q"); } Kind k; void none() { new Box<String>("z").get(); } }
