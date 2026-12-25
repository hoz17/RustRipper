//! The names of the values which move humanoid characters.

use ripper_io::UnityVersion;

const MUSCLES: [&str; 55] = [
    "Spine Front-Back",
    "Spine Left-Right",
    "Spine Twist Left-Right",
    "Chest Front-Back",
    "Chest Left-Right",
    "Chest Twist Left-Right",
    "UpperChest Front-Back",
    "UpperChest Left-Right",
    "UpperChest Twist Left-Right",
    "Neck Nod Down-Up",
    "Neck Tilt Left-Right",
    "Neck Turn Left-Right",
    "Head Nod Down-Up",
    "Head Tilt Left-Right",
    "Head Turn Left-Right",
    "Left Eye Down-Up",
    "Left Eye In-Out",
    "Right Eye Down-Up",
    "Right Eye In-Out",
    "Jaw Close",
    "Jaw Left-Right",
    "Left Upper Leg Front-Back",
    "Left Upper Leg In-Out",
    "Left Upper Leg Twist In-Out",
    "Left Lower Leg Stretch",
    "Left Lower Leg Twist In-Out",
    "Left Foot Up-Down",
    "Left Foot Twist In-Out",
    "Left Toes Up-Down",
    "Right Upper Leg Front-Back",
    "Right Upper Leg In-Out",
    "Right Upper Leg Twist In-Out",
    "Right Lower Leg Stretch",
    "Right Lower Leg Twist In-Out",
    "Right Foot Up-Down",
    "Right Foot Twist In-Out",
    "Right Toes Up-Down",
    "Left Shoulder Down-Up",
    "Left Shoulder Front-Back",
    "Left Arm Down-Up",
    "Left Arm Front-Back",
    "Left Arm Twist In-Out",
    "Left Forearm Stretch",
    "Left Forearm Twist In-Out",
    "Left Hand Down-Up",
    "Left Hand In-Out",
    "Right Shoulder Down-Up",
    "Right Shoulder Front-Back",
    "Right Arm Down-Up",
    "Right Arm Front-Back",
    "Right Arm Twist In-Out",
    "Right Forearm Stretch",
    "Right Forearm Twist In-Out",
    "Right Hand Down-Up",
    "Right Hand In-Out",
];

/// Bones which can also move away from their joints.
const FREE_BONES: [&str; 21] = [
    "Spine",
    "Chest",
    "UpperChest",
    "Neck",
    "Head",
    "LeftUpperLeg",
    "LeftLowerLeg",
    "LeftFoot",
    "LeftToes",
    "RightUpperLeg",
    "RightLowerLeg",
    "RightFoot",
    "RightToes",
    "LeftShoulder",
    "LeftUpperArm",
    "LeftLowerArm",
    "LeftHand",
    "RightShoulder",
    "RightUpperArm",
    "RightLowerArm",
    "RightHand",
];

/// The name of a value of a humanoid character, by its number in animations.
pub fn muscle_name(number: u32, version: UnityVersion) -> Option<String> {
    const PARTS: [&str; 7] = ["T.x", "T.y", "T.z", "Q.x", "Q.y", "Q.z", "Q.w"];
    const GOALS: [&str; 6] = ["Motion", "Root", "LeftFoot", "RightFoot", "LeftHand", "RightHand"];
    const FINGERS: [&str; 5] = ["Thumb", "Index", "Middle", "Ring", "Little"];
    const JOINTS: [&str; 4] = ["1 Stretched", "Spread", "2 Stretched", "3 Stretched"];
    let mut number = number as usize;
    if number < GOALS.len() * PARTS.len() {
        return Some(format!("{}{}", GOALS[number / PARTS.len()], PARTS[number % PARTS.len()]));
    }
    number -= GOALS.len() * PARTS.len();
    // The upper chest was added in Unity 5.6. Its muscles are in the middle of the list.
    let has_upper_chest = version.at_least(5, 6);
    if !has_upper_chest && number >= 6 {
        number += 3;
    }
    if let Some(name) = MUSCLES.get(number) {
        return Some((*name).to_owned());
    }
    number -= MUSCLES.len();
    let hand = FINGERS.len() * JOINTS.len();
    if number < 2 * hand {
        let side = if number < hand { "LeftHand" } else { "RightHand" };
        return Some(format!("{side}.{}.{}", FINGERS[number % hand / JOINTS.len()], JOINTS[number % JOINTS.len()]));
    }
    number -= 2 * hand;
    let added = |bone: &str| match bone {
        "UpperChest" => !has_upper_chest,
        "Head" | "LeftLowerLeg" | "RightLowerLeg" | "LeftUpperArm" | "RightUpperArm" => !version.at_least(2017, 3),
        _ => false,
    };
    let bone = FREE_BONES.iter().filter(|bone| !added(bone)).nth(number / 3)?;
    Some(format!("{bone}TDOF.{}", ["x", "y", "z"][number % 3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muscles_have_the_names_of_the_editor() {
        let version = UnityVersion::new(2022, 3, 10);
        let name = |number| muscle_name(number, version).unwrap();
        assert_eq!(name(0), "MotionT.x");
        assert_eq!(name(13), "RootQ.w");
        assert_eq!(name(14), "LeftFootT.x");
        assert_eq!(name(42), "Spine Front-Back");
        assert_eq!(name(97), "LeftHand.Thumb.1 Stretched");
        assert_eq!(name(136), "RightHand.Little.3 Stretched");
        assert_eq!(name(137), "SpineTDOF.x");
        assert_eq!(muscle_name(137 + 63, version), None);
        assert_eq!(muscle_name(48, UnityVersion::new(5, 5, 0)).unwrap(), "Neck Nod Down-Up");
    }
}
