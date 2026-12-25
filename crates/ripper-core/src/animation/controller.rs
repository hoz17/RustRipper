//! Creates the states, transitions and blend trees of an animator controller, which are separate objects in the editor.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ripper_io::tpk::TypeDatabase;
use ripper_io::{Pointer, UnityVersion, Value};

use super::names::{checksum, name_with_checksum};
use crate::convert::{convert, fill, push_default, set};

/// The file of references to objects which only exist in the project. Their path is the number of the object.
pub const NEW_OBJECT: i32 = i32::MIN;

/// An object which has to be written into the file of the controller.
pub struct NewObject {
    pub class_id: i32,
    pub number: i64,
    pub value: Value,
}

const STATE_TRANSITION: i32 = 1101;
const STATE: i32 = 1102;
const MACHINE: i32 = 1107;
const TRANSITION: i32 = 1109;
const BLEND_TREE: i32 = 206;
const AVATAR_MASK: i32 = 319;

/// Destinations of transitions from this number on are the entries and exits of state machines, not states.
const FIRST_SELECTOR: u32 = 30000;
/// The condition for a transition after a part of the animation. New versions have fields for it.
const EXIT_TIME: i64 = 5;

/// A state machine in a layer or in another one.
struct Machine {
    /// The names of the machines around it and its own, separated by points.
    path: String,
    object: usize,
    parent: Option<usize>,
    default_state: Option<usize>,
}

/// Where a transition leads to.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    State(usize),
    Machine(usize),
    Exit,
}

struct Builder<'a> {
    /// Finds the path of a bone from its checksum.
    bone_path: &'a dyn Fn(u32) -> Arc<str>,
    version: UnityVersion,
    /// The controller in the game.
    original: &'a Value,
    objects: Vec<NewObject>,
    texts: HashMap<u32, &'a str>,
}

/// Fills the layers and parameters of a controller, and creates the objects for them. Returns nothing for versions before Unity 5,
/// which store them differently.
pub fn build_controller(
    version: UnityVersion,
    bone_path: &dyn Fn(u32) -> Arc<str>,
    original: &Value,
    result: &mut Value,
) -> Vec<NewObject> {
    if !version.at_least(5, 0) {
        return Vec::new();
    }
    let texts = original.at("m_TOS").entries().iter().filter_map(|(key, text)| Some((key.as_i64()? as u32, text.as_str()?))).collect();
    let mut builder = Builder { bone_path, version, original, objects: Vec::new(), texts };
    builder.add_parameters(result);
    builder.add_layers(result);
    builder.objects
}

/// The content of a field which older versions store with a distance to it.
fn data(value: &Value) -> &Value {
    value.get("data").unwrap_or(value)
}

fn items<'v>(value: &'v Value, path: &str) -> impl ExactSizeIterator<Item = &'v Value> {
    value.at(path).items().iter().map(data)
}

impl<'a> Builder<'a> {
    fn text(&self, hash: i64) -> Arc<str> {
        match hash as u32 {
            0 => "".into(),
            hash => self.texts.get(&hash).map_or_else(|| name_with_checksum("name_", hash).into(), |text| (*text).into()),
        }
    }

    /// Creates an object which is not shown on its own in the editor.
    fn create(&mut self, class_id: i32) -> usize {
        let value = TypeDatabase::get().editor_type(class_id, self.version).map_or(Value::Bool(false), |node| Value::default_of(&node));
        let number = i64::from(class_id) * 100_000 + 2 * self.objects.len() as i64;
        self.objects.push(NewObject { class_id, number, value });
        let index = self.objects.len() - 1;
        self.set(index, "m_ObjectHideFlags", 1);
        index
    }

    fn set(&mut self, object: usize, path: &str, content: impl Into<crate::convert::Content>) {
        set(&mut self.objects[object].value, path, content);
    }

    fn pointer(&self, object: usize) -> Pointer {
        Pointer { file: NEW_OBJECT, path: self.objects[object].number }
    }

    /// Adds an object to a list of references.
    fn add_pointer(&mut self, object: usize, list: &str, pointer: Pointer) {
        if let Some(item) = push_default(&mut self.objects[object].value, list) {
            fill(item, pointer);
        }
    }

    /// Copies fields which have the same names in games.
    fn copy(&mut self, object: usize, from: &Value, fields: &[&str]) {
        for field in fields {
            if let (Some(value), Some(target)) = (from.get(field), self.objects[object].value.get_mut(field)) {
                copy_number(value, target);
            }
        }
    }

    fn add_parameters(&self, result: &mut Value) {
        let constant = self.original.at("m_Controller");
        let defaults = data(constant.at("m_DefaultValues"));
        for parameter in data(constant.at("m_Values")).at("m_ValueArray").items() {
            let Some(added) = push_default(result, "m_AnimatorParameters") else {
                return;
            };
            let kind = parameter.int("m_Type");
            set(added, "m_Name", &*self.text(parameter.int("m_ID")));
            set(added, "m_Type", kind);
            let (list, field) = match kind {
                1 => ("m_FloatValues", "m_DefaultFloat"),
                3 => ("m_IntValues", "m_DefaultInt"),
                _ => ("m_BoolValues", "m_DefaultBool"),
            };
            let default = match defaults.at(list) {
                Value::Bytes(bytes) => bytes.get(parameter.int("m_Index") as usize).map(|&byte| Value::Bool(byte != 0)),
                list => list.items().get(parameter.int("m_Index") as usize).cloned(),
            };
            if let (Some(default), Some(target)) = (default, added.get_mut(field)) {
                copy_number(&default, target);
            }
            set(added, "m_Controller", Pointer { file: NEW_OBJECT, path: CONTROLLER_NUMBER });
        }
    }

    fn add_layers(&mut self, result: &mut Value) {
        let original = self.original;
        let layers: Vec<&Value> = items(original, "m_Controller.m_LayerArray").collect();
        let machines: Vec<&Value> = items(original, "m_Controller.m_StateMachineArray").collect();
        // Layers can use the states of another one, with other animations.
        let set_of = |layer: &Value| {
            let field = layer.get("m_StateMachineMotionSetIndex").or_else(|| layer.get("m_StateMachineSynchronizedLayerIndex"));
            field.and_then(Value::as_i64).unwrap_or(0) as usize
        };
        let mut states: HashMap<i64, (usize, Vec<usize>)> = HashMap::new();
        let mut own_machines = HashMap::new();
        for (index, layer) in layers.iter().enumerate().filter(|(_, layer)| set_of(layer) == 0) {
            let machine = layer.int("m_StateMachineIndex");
            if let Some(constant) = machines.get(machine as usize) {
                let (root, created) = self.add_states(index, constant, &self.text(layer.int("m_Binding")));
                own_machines.insert(index, root);
                states.entry(machine).or_insert((index, created));
            }
        }
        for (index, layer) in layers.iter().enumerate() {
            let name = self.text(layer.int("m_Binding"));
            let root = own_machines.get(&index).copied().unwrap_or_else(|| self.create_machine(&name));
            let mask = self.create_mask(layer, &name);
            let Some(added) = push_default(result, "m_AnimatorLayers") else {
                return;
            };
            set(added, "m_Name", &*name);
            set(added, "m_StateMachine", self.pointer(root));
            if let Some(mask) = mask {
                set(added, "m_Mask", self.pointer(mask));
            }
            set(added, "m_Controller", Pointer { file: NEW_OBJECT, path: CONTROLLER_NUMBER });
            set(added, "m_SyncedLayerIndex", -1);
            for (from, to) in [
                ("(int&)m_LayerBlendingMode", "m_BlendingMode"),
                ("m_LayerBlendingMode", "m_BlendingMode"),
                ("m_DefaultWeight", "m_DefaultWeight"),
                ("m_IKPass", "m_IKPass"),
                ("m_SyncedLayerAffectsTiming", "m_SyncedLayerAffectsTiming"),
            ] {
                if let (Some(value), Some(target)) = (layer.get(from), added.get_mut(to)) {
                    copy_number(value, target);
                }
            }
            let set_index = set_of(layer);
            let machine = layer.int("m_StateMachineIndex");
            let (Some((source, created)), Some(constant)) = (states.get(&machine), machines.get(machine as usize)) else {
                continue;
            };
            if set_index == 0 {
                continue;
            }
            set(added, "m_SyncedLayerIndex", *source as i64);
            for (constant, &state) in items(constant, "m_StateConstantArray").zip(created) {
                let state = self.pointer(state);
                if let Some(motion) = self.motion(constant, set_index)
                    && let Some(pair) = push_default(added, "m_Motions")
                {
                    set(pair, "m_State", state);
                    set(pair, "m_Motion", motion);
                }
                let behaviours = self.behaviours(index, state_id(constant));
                if !behaviours.is_empty()
                    && let Some(pair) = push_default(added, "m_Behaviours")
                {
                    set(pair, "m_State", state);
                    for behaviour in behaviours {
                        if let Some(item) = push_default(pair, "m_StateMachineBehaviours") {
                            fill(item, behaviour);
                        }
                    }
                }
            }
        }
    }

    /// Creates an empty state machine with the usual places of its nodes in the window of the editor.
    fn create_machine(&mut self, name: &str) -> usize {
        let machine = self.create(MACHINE);
        self.set(machine, "m_Name", name);
        for (field, x, y) in [
            ("m_AnyStatePosition", 50, 20),
            ("m_EntryPosition", 50, 120),
            ("m_ExitPosition", 800, 120),
            ("m_ParentStateMachinePosition", 800, 20),
        ] {
            self.set(machine, &format!("{field}.x"), x);
            self.set(machine, &format!("{field}.y"), y);
        }
        machine
    }

    /// Creates the states and state machines of a layer. Returns the outer machine and the states in the order of the game.
    fn add_states(&mut self, layer: usize, constant: &Value, layer_name: &str) -> (usize, Vec<usize>) {
        let constants: Vec<&Value> = items(constant, "m_StateConstantArray").collect();
        let mut machines: Vec<Machine> = Vec::new();
        let mut by_path: HashMap<u32, usize> = HashMap::new();
        self.find_machine(layer_name, layer_name, &mut machines, &mut by_path);
        let mut states = Vec::new();
        let mut parents = Vec::new();
        for state in &constants {
            // The path of a state contains the names of the machines around it.
            let path = self.text(state_id(state).into());
            let name = self.text(state.int("m_NameID"));
            let around = path.strip_suffix(&*name).and_then(|path| path.strip_suffix('.')).unwrap_or(layer_name);
            parents.push(self.find_machine(around, layer_name, &mut machines, &mut by_path));
            states.push(self.create_state(state, layer, &name));
        }

        // Each machine has an entry and an exit, which have the checksum of its path.
        let selectors: Vec<&Value> = items(constant, "m_SelectorStateConstantArray").collect();
        let owners: Vec<usize> = selectors
            .iter()
            .map(|selector| {
                let hash = selector.int("m_FullPathID") as u32;
                by_path.get(&hash).copied().unwrap_or_else(|| {
                    // Nothing leads to the name of a machine without states.
                    let path = name_with_checksum(&format!("{layer_name}.Unknown_"), hash);
                    self.find_machine(&path, layer_name, &mut machines, &mut by_path)
                })
            })
            .collect();
        let target = |destination: i64| {
            let destination = destination as u32;
            match destination.checked_sub(FIRST_SELECTOR) {
                None => states.get(destination as usize).map(|_| Target::State(destination as usize)),
                Some(selector) => {
                    let owner = *owners.get(selector as usize)?;
                    Some(if selectors[selector as usize].int("m_IsEntry") != 0 { Target::Machine(owner) } else { Target::Exit })
                }
            }
        };

        for (index, state) in constants.iter().enumerate() {
            for transition in items(state, "m_TransitionConstantArray") {
                if let Some(target) = target(transition.int("m_DestinationState")) {
                    let created = self.create_state_transition(transition, target, &states, &machines);
                    self.add_pointer(states[index], "m_Transitions", self.pointer(created));
                }
            }
        }
        for transition in items(constant, "m_AnyStateTransitionConstantArray") {
            if let Some(target) = target(transition.int("m_DestinationState")) {
                let created = self.create_state_transition(transition, target, &states, &machines);
                self.add_pointer(machines[0].object, "m_AnyStateTransitions", self.pointer(created));
            }
        }

        // The last transition of an entry has no conditions. It leads to the default state.
        machines[0].default_state = usize::try_from(constant.int("m_DefaultState")).ok().filter(|&state| state < states.len());
        let mut exits = Vec::new();
        let mut defaults: HashMap<usize, Target> = HashMap::new();
        for (selector, &machine) in selectors.iter().zip(&owners) {
            let transitions: Vec<&Value> = items(selector, "m_TransitionConstantArray").collect();
            if selector.int("m_IsEntry") == 0 {
                exits.push((machine, transitions));
                continue;
            }
            for (index, transition) in transitions.iter().enumerate() {
                let Some(target) = target(transition.int("m_Destination")) else {
                    continue;
                };
                if index + 1 == transitions.len() && transition.at("m_ConditionConstantArray").items().is_empty() {
                    defaults.insert(machine, target);
                } else {
                    let created = self.create_transition(transition, target, &states, &machines);
                    self.add_pointer(machines[machine].object, "m_EntryTransitions", self.pointer(created));
                }
            }
        }
        for machine in 0..machines.len() {
            // The default state of a machine can be in a machine which it contains.
            let mut place = machine;
            let mut seen = HashSet::new();
            while seen.insert(place) {
                match defaults.get(&place) {
                    Some(Target::State(state)) => {
                        machines[machine].default_state = Some(*state);
                        break;
                    }
                    Some(Target::Machine(inner)) => place = *inner,
                    _ => break,
                }
            }
            if let Some(state) = machines[machine].default_state {
                self.set(machines[machine].object, "m_DefaultState", self.pointer(states[state]));
            }
        }

        for machine in 1..machines.len() {
            let parent = machines[machine].parent.unwrap_or(0);
            let pointer = self.pointer(machines[machine].object);
            if let Some(child) = push_default(&mut self.objects[machines[parent].object].value, "m_ChildStateMachines") {
                set(child, "m_StateMachine", pointer);
            }
        }
        for (machine, transitions) in exits {
            // What happens after a machine is stored in the one around it.
            let Some(parent) = machines[machine].parent else {
                continue;
            };
            let mut created = Vec::new();
            for (index, transition) in transitions.iter().enumerate() {
                let Some(target) = target(transition.int("m_Destination")) else {
                    continue;
                };
                // The editor adds the way to the default state itself.
                let is_last = index + 1 == transitions.len() && transition.at("m_ConditionConstantArray").items().is_empty();
                let default = machines[parent].default_state.map(Target::State);
                if is_last && (Some(target) == default || target == Target::Machine(parent)) {
                    continue;
                }
                created.push(self.create_transition(transition, target, &states, &machines));
            }
            self.add_exit(machines[parent].object, machines[machine].object, &created);
        }
        for (index, machine) in machines.iter().enumerate() {
            let own: Vec<usize> = (0..states.len()).filter(|&state| parents[state] == index).map(|state| states[state]).collect();
            for state in own {
                let pointer = self.pointer(state);
                if let Some(child) = push_default(&mut self.objects[machine.object].value, "m_ChildStates") {
                    set(child, "m_State", pointer);
                }
            }
            for behaviour in self.behaviours(layer, checksum(&machine.path)) {
                self.add_pointer(machine.object, "m_StateMachineBehaviours", behaviour);
            }
            arrange(&mut self.objects[machine.object].value);
        }
        (machines[0].object, states)
    }

    /// The machine with a path. It is created if it is new, together with those around it.
    fn find_machine(&mut self, path: &str, layer: &str, machines: &mut Vec<Machine>, by_path: &mut HashMap<u32, usize>) -> usize {
        let hash = checksum(path);
        if let Some(&machine) = by_path.get(&hash) {
            return machine;
        }
        // The name of the layer can contain points, but those of the machines cannot.
        let inner = path.strip_prefix(layer).and_then(|rest| rest.strip_prefix('.'));
        let parent = (!machines.is_empty()).then(|| match inner.and_then(|inner| inner.rsplit_once('.')) {
            Some((around, _)) => self.find_machine(&format!("{layer}.{around}"), layer, machines, by_path),
            None => 0,
        });
        let name = if machines.is_empty() { path } else { path.rsplit_once('.').map_or(path, |(_, name)| name) };
        let object = self.create_machine(name);
        machines.push(Machine { path: path.to_owned(), object, parent, default_state: None });
        by_path.insert(hash, machines.len() - 1);
        machines.len() - 1
    }

    fn create_state(&mut self, constant: &Value, layer: usize, name: &str) -> usize {
        let state = self.create(STATE);
        self.set(state, "m_Name", name);
        self.set(state, "m_Position.x", 50);
        self.set(state, "m_Position.y", 50);
        self.copy(state, constant, &["m_Speed", "m_CycleOffset", "m_IKOnFeet", "m_WriteDefaultValues", "m_Mirror"]);
        self.set(state, "m_Tag", &*self.text(constant.int("m_TagID")));
        for name in ["Speed", "Mirror", "CycleOffset", "Time"] {
            let parameter = constant.int(&format!("m_{name}ParamID"));
            self.set(state, &format!("m_{name}Parameter"), &*self.text(parameter));
            self.set(state, &format!("m_{name}ParameterActive"), parameter != 0);
        }
        if let Some(motion) = self.motion(constant, 0) {
            self.set(state, "m_Motion", motion);
        }
        for behaviour in self.behaviours(layer, state_id(constant)) {
            self.add_pointer(state, "m_StateMachineBehaviours", behaviour);
        }
        state
    }

    /// The scripts of a state or of a state machine.
    fn behaviours(&self, layer: usize, id: u32) -> Vec<Pointer> {
        let description = self.original.at("m_StateMachineBehaviourVectorDescription");
        let range = description
            .at("m_StateMachineBehaviourRanges")
            .entries()
            .iter()
            .find(|(key, _)| key.int("m_StateID") as u32 == id && key.int("m_LayerIndex") == layer as i64);
        let Some((_, range)) = range else {
            return Vec::new();
        };
        let (start, count) = (range.int("m_StartIndex") as usize, range.int("m_Count") as usize);
        let numbers = description.at("m_StateMachineBehaviourIndices").items().iter().skip(start).take(count);
        let scripts = self.original.at("m_StateMachineBehaviours").items();
        numbers.filter_map(|number| scripts.get(number.as_i64()? as usize)?.as_pointer()).filter(|script| !script.is_null()).collect()
    }

    /// The animation or blend tree of a state. Layers which share their states have different ones.
    fn motion(&mut self, state: &Value, set_index: usize) -> Option<Pointer> {
        let trees: Vec<&Value> = items(state, "m_BlendTreeConstantArray").collect();
        let tree = match state.at("m_BlendTreeConstantIndexArray").items().get(set_index) {
            Some(index) => *trees.get(usize::try_from(index.as_i64()?).ok()?)?,
            None => *trees.first().filter(|_| set_index == 0)?,
        };
        self.node_motion(state, &items(tree, "m_NodeArray").collect::<Vec<_>>(), 0, 0)
    }

    fn node_motion(&mut self, state: &Value, nodes: &[&Value], index: usize, depth: usize) -> Option<Pointer> {
        let node = nodes.get(index)?;
        if !node.at("m_ChildIndices").items().is_empty() {
            return (depth < 50).then(|| self.create_blend_tree(state, nodes, index, depth));
        }
        let clip = node.int("m_ClipID") as u32;
        // Old versions number the animations for each state.
        let clip = match state.get("m_LeafInfoArray") {
            Some(leaves) => leaves.items().iter().find_map(|leaf| {
                let place = leaf.at("m_IDArray").items().iter().position(|id| id.as_i64().map(|id| id as u32) == Some(clip))?;
                Some(leaf.int("m_IndexOffset") as usize + place)
            })?,
            None => clip as usize,
        };
        self.original.at("m_AnimationClips").items().get(clip)?.as_pointer().filter(|clip| !clip.is_null())
    }

    fn create_blend_tree(&mut self, state: &Value, nodes: &[&Value], index: usize, depth: usize) -> Pointer {
        let node = nodes[index];
        let tree = self.create(BLEND_TREE);
        self.set(tree, "m_Name", "Blend Tree");
        let kind = node.int("m_BlendType");
        self.set(tree, "m_BlendType", kind);
        for (from, to) in [("m_BlendEventID", "m_BlendParameter"), ("m_BlendEventYID", "m_BlendParameterY")] {
            let parameter = node.int(from) as u32;
            if parameter != u32::MAX {
                self.set(tree, to, &*self.text(parameter.into()));
            }
        }
        let thresholds: Vec<f32> =
            data(node.at("m_Blend1dData")).at("m_ChildThresholdArray").items().iter().filter_map(Value::as_f32).collect();
        let positions = data(node.at("m_Blend2dData")).at("m_ChildPositionArray").items();
        let direct = data(node.at("m_BlendDirectData"));
        self.set(tree, "m_UseAutomaticThresholds", false);
        self.set(tree, "m_MaxThreshold", 1);
        if kind == 0 && !thresholds.is_empty() {
            self.set(tree, "m_MinThreshold", f64::from(thresholds.iter().copied().fold(f32::INFINITY, f32::min)));
            self.set(tree, "m_MaxThreshold", f64::from(thresholds.iter().copied().fold(f32::NEG_INFINITY, f32::max)));
        }
        self.copy(tree, direct, &["m_NormalizedBlendValues"]);
        for (place, child) in node.at("m_ChildIndices").items().iter().enumerate() {
            let child = child.as_i64().unwrap_or(-1) as usize;
            let motion = if child == index { None } else { self.node_motion(state, nodes, child, depth + 1) };
            let parameter = direct.at("m_ChildBlendEventIDArray").items().get(place).and_then(Value::as_i64).filter(|_| kind == 4);
            let parameter = parameter.map(|parameter| self.text(parameter));
            let Some(added) = push_default(&mut self.objects[tree].value, "m_Childs") else {
                break;
            };
            if let Some(motion) = motion {
                set(added, "m_Motion", motion);
            }
            set(added, "m_TimeScale", 1);
            if let Some(&threshold) = thresholds.get(place).filter(|_| kind == 0) {
                set(added, "m_Threshold", f64::from(threshold));
            }
            if let Some(position) = positions.get(place).filter(|_| (1..=3).contains(&kind)) {
                set(added, "m_Position.x", f64::from(position.float("x")));
                set(added, "m_Position.y", f64::from(position.float("y")));
            }
            if let Some(parameter) = parameter {
                set(added, "m_DirectBlendParameter", &*parameter);
            }
            let Some(child) = nodes.get(child) else {
                continue;
            };
            set(added, "m_CycleOffset", f64::from(child.float("m_CycleOffset")));
            // Only animations can have another speed or be mirrored.
            if child.at("m_ChildIndices").items().is_empty() {
                let duration = child.float("m_Duration");
                set(added, "m_TimeScale", if duration == 0.0 { 1.0 } else { f64::from(1.0 / duration) });
                set(added, "m_Mirror", child.int("m_Mirror") != 0);
            }
        }
        self.pointer(tree)
    }

    fn create_state_transition(&mut self, constant: &Value, target: Target, states: &[usize], machines: &[Machine]) -> usize {
        let transition = self.create(STATE_TRANSITION);
        self.set(transition, "m_Name", &*self.text(constant.int("m_UserID")));
        let exit = items(constant, "m_ConditionConstantArray").find(|condition| condition.int("m_ConditionMode") == EXIT_TIME);
        if let Some(exit) = exit.filter(|_| constant.get("m_HasExitTime").is_none()) {
            self.set(transition, "m_ExitTime", f64::from(exit.float("m_ExitTime")));
            self.set(transition, "m_HasExitTime", true);
        }
        const FIELDS: [&str; 8] = [
            "m_TransitionDuration",
            "m_TransitionOffset",
            "m_ExitTime",
            "m_HasExitTime",
            "m_HasFixedDuration",
            "m_InterruptionSource",
            "m_OrderedInterruption",
            "m_CanTransitionToSelf",
        ];
        self.copy(transition, constant, &FIELDS);
        self.finish_transition(transition, constant, target, states, machines);
        transition
    }

    fn create_transition(&mut self, constant: &Value, target: Target, states: &[usize], machines: &[Machine]) -> usize {
        let transition = self.create(TRANSITION);
        self.finish_transition(transition, constant, target, states, machines);
        transition
    }

    /// Sets the conditions and the target of a transition.
    fn finish_transition(&mut self, transition: usize, constant: &Value, target: Target, states: &[usize], machines: &[Machine]) {
        for condition in items(constant, "m_ConditionConstantArray").filter(|c| c.int("m_ConditionMode") != EXIT_TIME) {
            let name = self.text(condition.int("m_EventID"));
            if let Some(added) = push_default(&mut self.objects[transition].value, "m_Conditions") {
                set(added, "m_ConditionMode", condition.int("m_ConditionMode"));
                set(added, "m_ConditionEvent", &*name);
                set(added, "m_EventTreshold", f64::from(condition.float("m_EventThreshold")));
            }
        }
        match target {
            Target::State(state) => self.set(transition, "m_DstState", self.pointer(states[state])),
            Target::Machine(machine) => self.set(transition, "m_DstStateMachine", self.pointer(machines[machine].object)),
            Target::Exit => self.set(transition, "m_IsExit", true),
        }
    }

    /// Adds the transitions from a machine to those which the machine around it has.
    fn add_exit(&mut self, parent: usize, machine: usize, transitions: &[usize]) {
        if transitions.is_empty() {
            return;
        }
        let pointers: Vec<Pointer> = transitions.iter().map(|&transition| self.pointer(transition)).collect();
        let from = self.pointer(machine);
        let Some(Value::Map(node, entries)) = self.objects[parent].value.get_mut("m_StateMachineTransitions") else {
            return;
        };
        let Some([key, list]) = node.element().map(|pair| pair.children.as_slice()) else {
            return;
        };
        let (mut key, mut list) = (Value::default_of(key), Value::default_of(list));
        fill(&mut key, from);
        if let Value::Array(node, items) = &mut list
            && let Some(element) = node.element()
        {
            for pointer in pointers {
                let mut item = Value::default_of(element);
                fill(&mut item, pointer);
                items.push(item);
            }
        }
        entries.push((key, list));
    }

    /// The mask of a layer, or `None` if the layer moves everything.
    fn create_mask(&mut self, layer: &Value, name: &str) -> Option<usize> {
        let words = layer.at("m_BodyMask");
        let words: Vec<u32> = ["word0", "word1", "word2"].iter().filter_map(|word| Some(words.get(word)?.as_i64()? as u32)).collect();
        let bones: Vec<&Value> = data(layer.at("m_SkeletonMask")).at("m_Data").items().iter().collect();
        let bit = |bit: usize| words.get(bit / 32).is_none_or(|word| word >> (bit % 32) & 1 == 1);
        let parts = BODY_PARTS.map(bit);
        if parts.iter().all(|part| *part) && bones.iter().all(|bone| bone.float("m_Weight") > 0.0) {
            return None;
        }
        let mask = self.create(AVATAR_MASK);
        self.set(mask, "m_Name", format!("{name} Mask").as_str());
        if let Some(Value::Array(node, items)) = self.objects[mask].value.get_mut("m_Mask")
            && let Some(element) = node.element()
        {
            *items = parts.iter().map(|&part| convert(&Value::UInt(part.into()), element)).collect();
        }
        for bone in bones {
            let path = (self.bone_path)(bone.int("m_PathHash") as u32);
            if let Some(added) = push_default(&mut self.objects[mask].value, "m_Elements") {
                set(added, "m_Path", &*path);
                set(added, "m_Weight", f64::from(bone.float("m_Weight")));
            }
        }
        Some(mask)
    }
}

/// The first bit of each part of the body in the masks of a game: the root, then 55 muscles, the targets of the feet and hands, and
/// the fingers of both hands.
const BODY_PARTS: [usize; 13] = [0, 1, 1 + 9, 1 + 21, 1 + 29, 1 + 37, 1 + 46, 60, 61, 56, 57, 58, 59];

/// The number which controllers have in their files.
const CONTROLLER_NUMBER: i64 = 9_100_000;

/// The checksum of the path of a state.
fn state_id(state: &Value) -> u32 {
    state.get("m_FullPathID").or_else(|| state.get("m_ID")).and_then(Value::as_i64).unwrap_or(0) as u32
}

/// Copies a number to a field with another type.
fn copy_number(value: &Value, target: &mut Value) {
    match value {
        Value::Float(number) => fill(target, f64::from(*number)),
        Value::Double(number) => fill(target, *number),
        value => match target {
            Value::Bool(target) => *target = value.as_i64().is_some_and(|number| number != 0),
            target => fill(target, value.as_i64().unwrap_or(0) as f64),
        },
    }
}

/// Places the states and machines beside each other, because games do not contain their places.
fn arrange(machine: &mut Value) {
    let count = machine.at("m_ChildStates").items().len() + machine.at("m_ChildStateMachines").items().len();
    let columns = (count as f64).sqrt().ceil().max(1.0) as usize;
    let mut place = 0;
    for list in ["m_ChildStates", "m_ChildStateMachines"] {
        let Some(Value::Array(_, children)) = machine.get_mut(list) else {
            continue;
        };
        for child in children {
            set(child, "m_Position.x", (300 + 250 * (place % columns)) as i64 as f64);
            set(child, "m_Position.y", (20 + 80 * (place / columns)) as i64 as f64);
            place += 1;
        }
    }
    let right = 300 + 250 * columns.max(2);
    set(machine, "m_ExitPosition.x", right as f64);
    set(machine, "m_ParentStateMachinePosition.x", right as f64);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Adds an element to a list and returns its content.
    fn add<'v>(value: &'v mut Value, list: &str) -> &'v mut Value {
        let added = push_default(value, list).unwrap();
        if added.get("data").is_some() { added.get_mut("data").unwrap() } else { added }
    }

    fn add_selector(machine: &mut Value, path: &str, is_entry: bool, targets: &[(u32, u32)]) {
        let selector = add(machine, "m_SelectorStateConstantArray");
        set(selector, "m_FullPathID", i64::from(checksum(path)) as f64);
        set(selector, "m_IsEntry", is_entry);
        for &(target, condition) in targets {
            let transition = add(selector, "m_TransitionConstantArray");
            set(transition, "m_Destination", f64::from(target));
            if condition != 0 {
                let added = add(transition, "m_ConditionConstantArray");
                set(added, "m_ConditionMode", 1);
                set(added, "m_EventID", f64::from(condition));
            }
        }
    }

    #[test]
    fn states_and_machines_become_objects() {
        let version = UnityVersion::new(2022, 3, 10);
        let types = TypeDatabase::get();
        let mut game = Value::default_of(&types.release_type(91, version).unwrap());
        let texts = ["Base", "Base.Idle", "Idle", "Base.Fight.Hit", "Hit", "Angry", "Speed"];
        let Some(Value::Map(_, entries)) = game.get_mut("m_TOS") else {
            panic!("no texts");
        };
        *entries = texts.iter().map(|text| (Value::UInt(checksum(text).into()), Value::String((*text).into()))).collect();
        let hash = |text: &str| f64::from(checksum(text));

        set(add(&mut game, "m_Controller.m_LayerArray"), "m_Binding", hash("Base"));
        let machine = add(&mut game, "m_Controller.m_StateMachineArray");
        for (path, name) in [("Base.Idle", "Idle"), ("Base.Fight.Hit", "Hit")] {
            let state = add(machine, "m_StateConstantArray");
            set(state, "m_FullPathID", hash(path));
            set(state, "m_NameID", hash(name));
        }
        // The state `Idle` leads to the machine `Fight`, and has a tree of two animations.
        let state = machine.get_mut("m_StateConstantArray").unwrap();
        let Value::Array(_, states) = state else {
            panic!("no states");
        };
        let idle = states[0].get_mut("data").unwrap();
        set(add(idle, "m_TransitionConstantArray"), "m_DestinationState", 30002);
        push_default(idle, "m_BlendTreeConstantIndexArray").unwrap();
        let tree = add(idle, "m_BlendTreeConstantArray");
        let root = add(tree, "m_NodeArray");
        set(root, "m_BlendEventID", hash("Speed"));
        set(root, "m_ClipID", -1);
        for (child, threshold) in [(1, 0.5), (2, 2.0)] {
            fill(push_default(root, "m_ChildIndices").unwrap(), child);
            fill(push_default(root, "m_Blend1dData.data.m_ChildThresholdArray").unwrap(), threshold);
        }
        for clip in 0..2 {
            let leaf = add(tree, "m_NodeArray");
            set(leaf, "m_ClipID", clip);
            set(leaf, "m_Duration", 2);
        }
        for path in 1..=2 {
            fill(push_default(&mut game, "m_AnimationClips").unwrap(), Pointer { file: 0, path });
        }
        let machine = game.get_mut("m_Controller").unwrap().get_mut("m_StateMachineArray").unwrap();
        let Value::Array(_, machines) = machine else {
            panic!("no machines");
        };
        let machine = machines[0].get_mut("data").unwrap();
        add_selector(machine, "Base", true, &[(1, checksum("Angry")), (0, 0)]);
        add_selector(machine, "Base", false, &[(0, 0)]);
        add_selector(machine, "Base.Fight", true, &[(1, 0)]);
        add_selector(machine, "Base.Fight", false, &[(1, checksum("Angry")), (0, 0)]);

        let mut result = Value::default_of(&types.editor_type(91, version).unwrap());
        let objects = build_controller(version, &|_| "".into(), &game, &mut result);
        let find = |class_id: i32, name: &str| {
            let found: Vec<_> = objects.iter().filter(|o| o.class_id == class_id && o.value.str("m_Name") == name).collect();
            assert_eq!(found.len(), 1, "{class_id} {name}");
            found[0]
        };
        let (base, fight) = (find(MACHINE, "Base"), find(MACHINE, "Fight"));
        let (idle, hit) = (find(STATE, "Idle"), find(STATE, "Hit"));
        let tree = find(BLEND_TREE, "Blend Tree");
        assert_eq!(result.at("m_AnimatorLayers").items()[0].pointer("m_StateMachine").path, base.number);
        assert_eq!(base.value.at("m_ChildStates").items()[0].pointer("m_State").path, idle.number);
        assert_eq!(base.value.at("m_ChildStateMachines").items()[0].pointer("m_StateMachine").path, fight.number);
        assert_eq!(base.value.pointer("m_DefaultState").path, idle.number);
        assert_eq!(fight.value.pointer("m_DefaultState").path, hit.number);
        assert_eq!(base.value.at("m_EntryTransitions").items().len(), 1);
        // The way from `Fight` to the default state of `Base` is not stored.
        let [(from, exits)] = base.value.at("m_StateMachineTransitions").entries() else {
            panic!("not one machine with exits");
        };
        assert_eq!((from.as_pointer().unwrap().path, exits.items().len()), (fight.number, 1));
        let transition = idle.value.at("m_Transitions").items()[0].as_pointer().unwrap().path;
        let transition = objects.iter().find(|o| o.number == transition).unwrap();
        assert_eq!((transition.class_id, transition.value.pointer("m_DstStateMachine").path), (STATE_TRANSITION, fight.number));

        assert_eq!(idle.value.pointer("m_Motion").path, tree.number);
        assert_eq!(tree.value.str("m_BlendParameter"), "Speed");
        assert_eq!((tree.value.float("m_MinThreshold"), tree.value.float("m_MaxThreshold")), (0.5, 2.0));
        let children = tree.value.at("m_Childs").items();
        assert_eq!(children.iter().map(|c| c.pointer("m_Motion").path).collect::<Vec<_>>(), [1, 2]);
        assert_eq!((children[1].float("m_Threshold"), children[1].float("m_TimeScale")), (2.0, 0.5));
    }
}
