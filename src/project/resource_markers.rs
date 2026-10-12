//! Mutable workspace resource markers, shared by workspace snapshots.
use super::{Project, ProjectKind, resources::{Resource, ResourceKind}};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct MarkerInfo {
    pub id: u64,
    pub resource: Resource,
    pub marker_type: String,
    pub attributes: HashMap<String, Value>,
}

#[derive(Debug, Default)]
struct State {
    next_id: u64,
    markers: BTreeMap<u64, MarkerInfo>,
}

#[derive(Clone, Debug, Default)]
pub struct ResourceMarkers(Arc<Mutex<State>>);

#[derive(Clone, Debug)]
pub struct ResourceMarker {
    id: u64,
    store: ResourceMarkers,
}

impl ResourceMarkers {
    pub fn create(&self, resource: Resource, marker_type: impl Into<String>, attributes: HashMap<String, Value>) -> std::io::Result<ResourceMarker> {
        if !resource.exists() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "Marker resource does not exist"));
        }
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.next_id += 1;
        let id = state.next_id;
        state.markers.insert(id, MarkerInfo { id, resource, marker_type: marker_type.into(), attributes });
        Ok(ResourceMarker { id, store: self.clone() })
    }

    /// Atomically replace one builder's markers without deleting other builders' markers.
    pub fn replace(&self, resource: Resource, types: &[&str], markers: Vec<(String, HashMap<String, Value>)>) {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.markers.retain(|_, marker| marker.resource != resource || !types.contains(&marker.marker_type.as_str()));
        if !resource.exists() { return; }
        for (marker_type, attributes) in markers {
            state.next_id += 1;
            let id = state.next_id;
            state.markers.insert(id, MarkerInfo { id, resource: resource.clone(), marker_type, attributes });
        }
    }

    /// Eclipse resources' ValidateProjectEncoding; the language server may hide
    /// this marker from its client, but findMarkers still exposes it.
    pub fn validate_project_encoding(&self, project: &Project, severity: i64) {
        const MARKER_TYPE: &str = "org.eclipse.core.resources.noExplicitEncoding";
        if project.kind == ProjectKind::Default { return; }
        let resource = Resource { project: project.root.clone(), path: project.root.clone(),
            location: project.location.clone(), kind: ResourceKind::Project };
        if severity < 0 || project.explicit_encoding().is_some() {
            self.replace(resource, &[MARKER_TYPE], Vec::new());
            return;
        }
        let attributes = HashMap::from([
            ("message".into(), Value::String(format!("Project '{}' has no explicit encoding set", project.name))),
            ("location".into(), Value::String(format!("/{}", project.name))),
            ("severity".into(), Value::from(severity)),
        ]);
        if let Some(existing) = self.find(&resource, 1).into_iter().find(|marker|
            marker.marker_type == MARKER_TYPE && marker.attributes.get("message") == attributes.get("message")
                && marker.attributes.get("location") == attributes.get("location")) {
            let marker = ResourceMarker { id: existing.id, store: self.clone() };
            let _ = marker.set_attributes(attributes);
        } else {
            let _ = self.create(resource, MARKER_TYPE, attributes);
        }
    }

    pub fn validate_maven_configuration(&self, project: &Project) -> bool {
        const MARKER_TYPE: &str = "org.eclipse.m2e.core.maven2Problem.configuration";
        if project.kind != ProjectKind::Maven { return false; }
        let resource = Resource { project: project.root.clone(), path: project.root.clone(),
            location: project.location.clone(), kind: ResourceKind::Project };
        let existing = self.find(&resource, 0).into_iter().filter(|marker| marker.marker_type == MARKER_TYPE).collect::<Vec<_>>();
        let stale = super::maven::compiler_configuration_changed(project);
        if stale && existing.is_empty() {
            let _ = self.create(resource, MARKER_TYPE, HashMap::from([
                ("message".into(), Value::String(super::maven::CONFIGURATION_UPDATE_REQUIRED.into())),
                ("severity".into(), Value::from(1)),
            ]));
            true
        } else if !stale && !existing.is_empty() {
            self.replace(resource, &[MARKER_TYPE], Vec::new());
            true
        } else { false }
    }

    /// `findMarkers(null, true, depth)`; resources use workspace paths, including links.
    pub fn find(&self, resource: &Resource, depth: usize) -> Vec<MarkerInfo> {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).markers.values()
            .filter(|marker| marker.resource.exists())
            .filter(|marker| marker.resource.path.strip_prefix(&resource.path).is_ok_and(|relative| relative.components().count() <= depth))
            .cloned().collect()
    }
}

impl ResourceMarker {
    pub fn exists(&self) -> bool {
        self.store.0.lock().unwrap_or_else(|error| error.into_inner()).markers.get(&self.id).is_some_and(|marker| marker.resource.exists())
    }

    pub fn delete(&self) {
        self.store.0.lock().unwrap_or_else(|error| error.into_inner()).markers.remove(&self.id);
    }

    pub fn set_attributes(&self, attributes: HashMap<String, Value>) -> std::io::Result<()> {
        let mut state = self.store.0.lock().unwrap_or_else(|error| error.into_inner());
        let marker = state.markers.get_mut(&self.id)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "Marker has been deleted"))?;
        if !marker.resource.exists() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "Marker resource does not exist"));
        }
        marker.attributes.extend(attributes);
        Ok(())
    }
}
