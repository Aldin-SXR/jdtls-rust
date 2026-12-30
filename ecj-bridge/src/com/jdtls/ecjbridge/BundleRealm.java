package com.jdtls.ecjbridge;

import java.nio.file.*;
import java.util.*;
import java.util.concurrent.*;
import java.util.jar.*;
import org.eclipse.osgi.launch.Equinox;
import org.eclipse.osgi.util.ManifestElement;
import org.eclipse.osgi.container.ModuleContainer;
import org.osgi.framework.*;
import org.osgi.framework.startlevel.BundleStartLevel;
import org.osgi.framework.wiring.*;
import org.osgi.framework.namespace.IdentityNamespace;
import org.osgi.resource.Namespace;

public final class BundleRealm implements AutoCloseable {
 private final Equinox framework;
 private final Map<Long,Bundle> handles=new HashMap<>();
 private final Map<String,Object> extensions=new HashMap<>();
 private final Object registry;
 private final Class<?> registryType, elementType, monitorType;
 private final Object monitor;
 public BundleRealm(String plugins,String storage,String api) throws Exception {
  framework=new Equinox(Map.of(Constants.FRAMEWORK_STORAGE,storage,Constants.FRAMEWORK_STORAGE_CLEAN,"onFirstInit",Constants.FRAMEWORK_BEGINNING_STARTLEVEL,"4"));
  framework.start();
  var context=framework.getBundleContext();
  var startup=Set.of("org.eclipse.equinox.common","org.eclipse.core.jobs","org.eclipse.equinox.registry","org.eclipse.equinox.preferences","org.eclipse.core.contenttype","org.eclipse.equinox.app","org.eclipse.core.runtime","org.osgi.service.prefs","org.osgi.service.event","org.osgi.util.function","org.osgi.util.promise","org.apache.felix.scr");
  List<Bundle> installed=new ArrayList<>();
  try(var files=Files.list(Path.of(plugins))) {for(var file:files.sorted().toList())if(file.toString().endsWith(".jar") && !file.getFileName().toString().startsWith("org.eclipse.osgi-") && !file.getFileName().toString().startsWith("org.eclipse.osgi_"))installed.add(context.installBundle(file.toUri().toString()));}
  for(var bundle:installed)if(startup.contains(bundle.getSymbolicName()))bundle.start(Bundle.START_ACTIVATION_POLICY);
  var runtime=installed.stream().filter(b->b.getSymbolicName().equals("org.eclipse.core.runtime")).findFirst().orElseThrow();
  registry=runtime.loadClass("org.eclipse.core.runtime.Platform").getMethod("getExtensionRegistry").invoke(null);
  registryType=runtime.loadClass("org.eclipse.core.runtime.IExtensionRegistry");
  elementType=runtime.loadClass("org.eclipse.core.runtime.IConfigurationElement");
  monitorType=runtime.loadClass("org.eclipse.core.runtime.IProgressMonitor");
  monitor=runtime.loadClass("org.eclipse.core.runtime.NullProgressMonitor").getConstructor().newInstance();
  var core=context.installBundle(Path.of(api).toUri().toString()); core.start(Bundle.START_ACTIVATION_POLICY);
 }
 private Bundle bundle(Map<String,Object> request) {long id=((Number)request.get("id")).longValue(); var b=handles.get(id);if(b==null)b=framework.getBundleContext().getBundle(id);if(b==null)throw new IllegalArgumentException("No bundle "+id);return b;}
 private Map<String,Object> info(Bundle b) {handles.put(b.getBundleId(),b);return Map.of("id",b.getBundleId(),"state",b.getState(),"location",b.getLocation(),"symbolicName",Objects.toString(b.getSymbolicName(),""),"version",b.getVersion().toString(),"fragment",(b.adapt(BundleRevision.class).getTypes()&BundleRevision.TYPE_FRAGMENT)!=0);}
 public synchronized Object request(String op,Map<String,Object> request) throws Exception {
  var context=framework.getBundleContext(); var wiring=context.getBundle(0).adapt(FrameworkWiring.class);
  return switch(op) {
   case "metadata" -> {try(var jar=new JarFile((String)request.get("archive"))) {var manifest=jar.getManifest();if(manifest==null)throw new IllegalArgumentException("No bundle manifest");var attrs=manifest.getMainAttributes();var name=attrs.getValue(Constants.BUNDLE_SYMBOLICNAME);var version=attrs.getValue(Constants.BUNDLE_VERSION);if(name==null||version==null)throw new IllegalArgumentException("No bundle identity");var names=ManifestElement.parseHeader(Constants.BUNDLE_SYMBOLICNAME,name);yield Map.of("symbolicName",names[0].getValue(),"version",Version.parseVersion(version).toString(),"singleton","true".equals(names[0].getDirective(Constants.SINGLETON_DIRECTIVE)));}}
   case "find" -> {var name=(String)request.get("symbolicName");if(Constants.SYSTEM_BUNDLE_SYMBOLICNAME.equals(name))name=context.getBundle(Constants.SYSTEM_BUNDLE_LOCATION).getSymbolicName();var directives=Map.of(Namespace.REQUIREMENT_FILTER_DIRECTIVE,"("+IdentityNamespace.IDENTITY_NAMESPACE+"="+name+")");yield wiring.findProviders(ModuleContainer.createRequirement(IdentityNamespace.IDENTITY_NAMESPACE,directives,Map.of())).stream().map(c->c.getRevision().getBundle()).filter(b->b.getState()!=Bundle.UNINSTALLED).sorted((a,b)->b.getVersion().compareTo(a.getVersion())).map(this::info).toList();}
   case "install" -> info(context.installBundle((String)request.get("location")));
   case "get" -> {var b=context.getBundle((String)request.get("location"));yield b==null?null:info(b);}
   case "state" -> bundle(request).getState();
   case "loadClass" -> {bundle(request).loadClass((String)request.get("name"));yield true;}
   case "uninstall" -> {var b=bundle(request);if(wiring.getDependencyClosure(List.of(b)).stream().anyMatch(x->"org.eclipse.jdt.ls.core".equals(x.getSymbolicName())))yield false;b.uninstall();extensions.keySet().removeIf(key->key.startsWith(b.getBundleId()+"/"));yield true;}
   case "refresh" -> {List<Bundle> targets=new ArrayList<>();for(var id:(List<?>)request.get("ids")){var b=handles.get(((Number)id).longValue());if(b!=null)targets.add(b);}if(!targets.isEmpty()){var latch=new CountDownLatch(1);var error=new java.util.concurrent.atomic.AtomicReference<Throwable>();wiring.refreshBundles(targets,event->{if(event.getType()==FrameworkEvent.ERROR){error.set(event.getThrowable());latch.countDown();}else if(event.getType()==FrameworkEvent.PACKAGES_REFRESHED)latch.countDown();});if(!latch.await(30,TimeUnit.SECONDS))throw new IllegalStateException("Bundle refresh timed out");if(error.get()!=null)throw new IllegalStateException("Bundle refresh failed",error.get());}yield true;}
   case "start" -> {var b=bundle(request);if(b.getState()==Bundle.UNINSTALLED)throw new IllegalStateException("Cannot start uninstalled bundle");if(b.getState()!=Bundle.STARTING&&b.getBundleId()!=0&&(b.adapt(BundleRevision.class).getTypes()&BundleRevision.TYPE_FRAGMENT)==0){b.adapt(BundleStartLevel.class).setStartLevel(4);b.start(Bundle.START_ACTIVATION_POLICY);}yield info(b);}
   case "extension" -> {List<String> results=new ArrayList<>();for(var element:elements((String)request.get("point"))){var extension=elementType.getMethod("createExecutableExtension",String.class).invoke(element,"class");results.add(extension.toString());}yield results;}
   case "configurationElements" -> {awaitContributions();List<Object> results=new ArrayList<>();for(var element:elements((String)request.get("point")))results.add(configurationElement(element));yield results;}
   case "invoke" -> {Object result=null;boolean found=false;for(var element:elements("org.eclipse.jdt.ls.core.delegateCommandHandler")){var className=elementType.getMethod("getAttribute",String.class).invoke(element,"class");if(Objects.equals(className,request.get("class")) && (request.get("bundleId")==null || contributorId(element)==((Number)request.get("bundleId")).longValue())){String key=contributorId(element)+"/"+className;Object extension=extensions.get(key);if(extension==null){extension=elementType.getMethod("createExecutableExtension",String.class).invoke(element,"class");extensions.put(key,extension);}result=extension.getClass().getMethod("executeCommand",String.class,List.class,monitorType).invoke(extension,request.get("command"),request.get("arguments"),monitor);found=true;break;}}if(!found)throw new IllegalArgumentException("No delegate handler "+request.get("class"));yield result;}
   default -> throw new IllegalArgumentException("Unknown bundle operation "+op);
  };
 }
 /** The registry can learn of a resolved bundle after the call that loaded it: wait for those with a plugin.xml. */
 private void awaitContributions() throws Exception {
  var known=registry.getClass().getMethod("hasContributor",String.class); known.setAccessible(true);
  long deadline=System.nanoTime()+TimeUnit.SECONDS.toNanos(10);
  for(var bundle:framework.getBundleContext().getBundles()) {
   if(bundle.getBundleId()==0||(bundle.getState()&(Bundle.RESOLVED|Bundle.STARTING|Bundle.ACTIVE))==0||(bundle.adapt(BundleRevision.class).getTypes()&BundleRevision.TYPE_FRAGMENT)!=0||bundle.getEntry("plugin.xml")==null)continue;
   // The registry ignores bundles that are not singletons.
   var names=ManifestElement.parseHeader(Constants.BUNDLE_SYMBOLICNAME,bundle.getHeaders("").get(Constants.BUNDLE_SYMBOLICNAME));
   if(names==null||!"true".equals(names[0].getDirective(Constants.SINGLETON_DIRECTIVE)))continue;
   while(!(Boolean)known.invoke(registry,Long.toString(bundle.getBundleId()))&&System.nanoTime()<deadline)Thread.sleep(5);
  }
 }
 private long contributorId(Object element) throws Exception {
  Object contributor=elementType.getMethod("getContributor").invoke(element);
  return Long.parseLong((String)contributor.getClass().getMethod("getActualId").invoke(contributor));
 }
 private Map<String,Object> configurationElement(Object element) throws Exception {
  Map<String,String> attributes=new LinkedHashMap<>();
  for(String name:(String[])elementType.getMethod("getAttributeNames").invoke(element))attributes.put(name,(String)elementType.getMethod("getAttribute",String.class).invoke(element,name));
  List<Object> children=new ArrayList<>();
  for(Object child:(Object[])elementType.getMethod("getChildren").invoke(element))children.add(configurationElement(child));
  Bundle bundle=framework.getBundleContext().getBundle(contributorId(element));
  return Map.of("name",elementType.getMethod("getName").invoke(element),"attributes",attributes,"children",children,"bundle",info(bundle));
 }
 private Object[] elements(String point) throws Exception {return(Object[])registryType.getMethod("getConfigurationElementsFor",String.class).invoke(registry,point);}
 @Override public void close() throws Exception {framework.stop();framework.waitForStop(10000);}
}
