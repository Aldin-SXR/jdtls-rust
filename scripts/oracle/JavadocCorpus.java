package parity.corpus;
import org.eclipse.jdt.ls.core.internal.javadoc.JavaDoc2MarkdownConverter;
import org.eclipse.jdt.ls.core.internal.javadoc.JavaDoc2PlainTextConverter;
import java.nio.file.*;
import java.util.*;
public class JavadocCorpus {
 public static void main(String[] args)throws Exception {
  Path dir=Path.of(args[0]);for(String kind:List.of("in","md","txt"))Files.createDirectories(dir.resolve(kind));
  var values=new TreeMap<String,String>();
  for(var f:AbstractJavadocConverterTest.class.getDeclaredFields())if(f.getType()==String.class){f.setAccessible(true);values.put(f.getName(),(String)f.get(null));}
  values.put("inline-tags","A <b>bold</b> paragraph with {@code String} and {@literal <T>}.\n@param value input\n@return converted value");
  values.put("nested-lists","<ul><li>one<ul><li>nested</li></ul></li><li>two</li></ul>");
  values.put("code-block","<pre>if (x &lt; 2) {\n  return x;\n}</pre>");
  values.put("html-comment","before <!-- hidden <b>text</b> --> after");
  values.put("heading-and-paragraphs","<h2>Title</h2><p>First paragraph.</p><p>Second <em>paragraph</em>.</p>");
  values.put("entities","&lt;T&gt; &amp; &quot;quoted&quot; &nbsp; &#169;");
  values.put("definition-list","<dl><dt>term</dt><dd>description</dd><dt>other</dt><dd>another</dd></dl>");
  values.put("ordered-list","<ol><li>first</li><li>second</li></ol>");
  values.put("link","<a href=\"https://example.com/docs?a=1&amp;b=2\">documentation</a>");
  values.put("multiline-code","{@code Map<String, Integer> values =\n    new HashMap<>();}");
  values.put("block-tags","Description.\n@param <T> element type\n@param value input\n@throws IOException on failure\n@since 1.0\n@deprecated use another method");
  values.put("image","<img src=\"diagram.png\" alt=\"Diagram\"> caption");
  for(var entry:values.entrySet()){String name=entry.getKey()+".txt",s=entry.getValue();Files.writeString(dir.resolve("in").resolve(name),s);Files.writeString(dir.resolve("md").resolve(name),new JavaDoc2MarkdownConverter(s).getAsString());Files.writeString(dir.resolve("txt").resolve(name),new JavaDoc2PlainTextConverter(s).getAsString());}
  System.out.println(values.size()+" native corpus inputs");
 }
}
