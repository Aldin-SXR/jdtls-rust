package org.eclipse.jdt.ls.core.internal;

import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

import org.eclipse.core.internal.resources.Resource;
import org.eclipse.core.resources.IProject;
import org.eclipse.core.resources.ResourcesPlugin;
import org.eclipse.core.runtime.IProgressMonitor;
import org.eclipse.core.runtime.NullProgressMonitor;
import org.eclipse.jdt.core.JavaCore;
import org.eclipse.jdt.ls.core.internal.managers.ProjectsManager;
import org.eclipse.jdt.ls.core.internal.managers.StandardProjectsManager;
import org.eclipse.jdt.ls.core.internal.preferences.PreferenceManager;
import org.eclipse.jdt.ls.core.internal.preferences.Preferences;

/** Calls the real manager and resource model; no replacement policy. */
public final class ProjectsManagerTestCommand implements IDelegateCommandHandler {
    @Override
    @SuppressWarnings("unchecked")
    public Object executeCommand(String command, List<Object> arguments, IProgressMonitor ignored) throws Exception {
        Map<String, Object> input = (Map<String, Object>) arguments.get(0);
        Preferences preferences = new Preferences();
        PreferenceManager preferenceManager = new PreferenceManager() {
            @Override public Preferences getPreferences() { return preferences; }
            @Override public org.eclipse.jdt.ls.core.internal.preferences.ClientPreferences getClientPreferences() {
                return JavaLanguageServerPlugin.getPreferencesManager().getClientPreferences();
            }
        };
        ProjectsManager manager = new StandardProjectsManager(preferenceManager);
        NullProgressMonitor monitor = new NullProgressMonitor();
        if ("initializeEmpty".equals(input.get("api"))) {
            manager.initializeProjects(Collections.emptyList(), monitor);
            JobHelpers.waitForJobsToComplete();
            List<Map<String, Object>> projects = new ArrayList<>();
            for (IProject project : ResourcesPlugin.getWorkspace().getRoot().getProjects()) {
                Map<String, Object> result = new LinkedHashMap<>();
                result.put("name", project.getName());
                result.put("location", project.getLocation().toOSString());
                result.put("exists", project.exists());
                result.put("isDefault", project.equals(ProjectsManager.getDefaultProject()));
                projects.add(result);
            }
            return projects;
        }
        IProject project = ResourcesPlugin.getWorkspace().getRoot().getProject((String) input.get("project"));
        if ("writeResource".equals(input.get("api"))) {
            var file = project.getFile((String) input.get("path"));
            file.setContents(new java.io.ByteArrayInputStream(((String) input.get("content")).getBytes(java.nio.charset.StandardCharsets.UTF_8)),
                    org.eclipse.core.resources.IResource.FORCE, monitor);
            JobHelpers.waitForJobsToComplete();
            return true;
        }
        if ("updateProject".equals(input.get("api"))) {
            manager.updateProject(project, true);
            JobHelpers.waitForJobsToComplete();
            return true;
        }
        if (!project.exists() || !project.hasNature(JavaCore.NATURE_ID)) {
            throw new IllegalArgumentException("Fixture is not a Java project: " + project.getName());
        }
        if ("facts".equals(input.get("api"))) {
            var javaProject = JavaCore.create(project);
            Map<String, Object> result = new LinkedHashMap<>();
            result.put("options", javaProject.getOptions(true));
            result.put("ownOptions", javaProject.getOptions(false));
            List<Object> units = new ArrayList<>();
            for (var fragment : javaProject.getPackageFragments()) {
                for (var unit : fragment.getCompilationUnits()) {
                    units.add(Map.of("path", unit.getPath().toString(), "exists", unit.exists(), "workingCopy", unit.isWorkingCopy()));
                }
            }
            result.put("units", units);
            List<Object> elements = new ArrayList<>();
            for (var fragment : javaProject.getPackageFragments()) {
                for (var unit : fragment.getCompilationUnits()) {
                    collectElements(unit, elements);
                }
            }
            result.put("elements", elements);
            List<Object> markers = new ArrayList<>();
            for (var marker : project.findMarkers(null, true, org.eclipse.core.resources.IResource.DEPTH_INFINITE)) {
                markers.add(Map.of("type", marker.getType(), "attributes", marker.getAttributes(),
                    "resource", marker.getResource().getFullPath().toString()));
            }
            result.put("markers", markers);
            List<Object> builders = new ArrayList<>();
            for (var builder : project.getDescription().getBuildSpec()) {
                builders.add(Map.of("name", builder.getBuilderName(), "full", builder.isBuilding(org.eclipse.core.resources.IncrementalProjectBuilder.FULL_BUILD)));
            }
            result.put("builders", builders);
            return result;
        }
        List<String> original = JavaLanguageServerPlugin.getPreferencesManager().getPreferences().getResourceFilters();
        try {
            // Upstream imports directly before configureFilters is called.
            // LSP initialize has already installed filters; restore that initial
            // resource state using the actual manager API before the test steps.
            preferences.setResourceFilters(null);
            manager.configureFilters(monitor);
            JobHelpers.waitForJobsToComplete();
            preferences.setResourceFilters(original);
            List<Map<String, Object>> results = new ArrayList<>();
            for (Map<String, Object> operation : (List<Map<String, Object>>) input.get("operations")) {
                if (operation.containsKey("patterns")) {
                    preferences.setResourceFilters((List<String>) operation.get("patterns"));
                    manager.configureFilters(monitor);
                    JobHelpers.waitForJobsToComplete();
                }
                Map<String, Object> result = new LinkedHashMap<>();
                result.put("patterns", preferences.getResourceFilters());
                List<Boolean> filtered = new ArrayList<>();
                for (String path : (List<String>) input.get("paths")) {
                    Resource resource = (Resource) project.getFolder(path);
                    filtered.add(resource.isFiltered());
                }
                result.put("filtered", filtered);
                results.add(result);
            }
            return results;
        } finally {
            preferences.setResourceFilters(original);
            manager.configureFilters(monitor);
            JobHelpers.waitForJobsToComplete();
        }
    }

    private static void collectElements(org.eclipse.jdt.core.IJavaElement element, List<Object> result)
            throws org.eclipse.jdt.core.JavaModelException {
        result.add(Map.of("name", element.getElementName(), "kind", element.getElementType(),
            "handle", element.getHandleIdentifier()));
        if (element instanceof org.eclipse.jdt.core.IParent parent) {
            for (var child : parent.getChildren()) collectElements(child, result);
        }
    }
}
