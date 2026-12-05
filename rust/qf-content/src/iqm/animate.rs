use std::sync::Arc;

use qf_math::Vec3;

use super::{BakedIqmModel, IqmBakedSurface, IqmBounds, IqmError, IqmModel, normalize_quaternion};

/// One old/current IQM frame pair and its interpolation fraction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IqmFrameSample {
    pub old_frame: usize,
    pub frame: usize,
    pub fraction: f32,
}

/// A per-joint Qfusion rotator-bone angle rotation.
///
/// The angles use Qfusion's `[PITCH, YAW, ROLL]` component order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IqmBoneRotation {
    pub joint: usize,
    pub angles: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DualQuat {
    real: [f32; 4],
    dual: [f32; 4],
}

impl DualQuat {
    #[cfg(test)]
    fn identity() -> Self {
        Self {
            real: [0.0, 0.0, 0.0, 1.0],
            dual: [0.0, 0.0, 0.0, 0.0],
        }
    }
}

fn array_is_finite(values: impl IntoIterator<Item = f32>) -> bool {
    values.into_iter().all(|value| value.is_finite())
}

fn quat_multiply(q1: [f32; 4], q2: [f32; 4]) -> [f32; 4] {
    [
        q1[3] * q2[0] + q1[0] * q2[3] + q1[1] * q2[2] - q1[2] * q2[1],
        q1[3] * q2[1] + q1[1] * q2[3] + q1[2] * q2[0] - q1[0] * q2[2],
        q1[3] * q2[2] + q1[2] * q2[3] + q1[0] * q2[1] - q1[1] * q2[0],
        q1[3] * q2[3] - q1[0] * q2[0] - q1[1] * q2[1] - q1[2] * q2[2],
    ]
}

fn normalize_quat4(mut quat: [f32; 4]) -> Option<[f32; 4]> {
    if !array_is_finite(quat) {
        return None;
    }
    let length = quat[0] * quat[0] + quat[1] * quat[1] + quat[2] * quat[2] + quat[3] * quat[3];
    if length.is_finite() && length > 1e-8 {
        let inverse_length = 1.0 / length.sqrt();
        for value in &mut quat {
            *value *= inverse_length;
        }
        Some(quat)
    } else {
        None
    }
}

fn from_quat_and_vector(quat: [f32; 4], translate: [f32; 3]) -> Option<DualQuat> {
    let real = normalize_quat4(quat)?;
    let [qx, qy, qz, qw] = real;
    let [tx, ty, tz] = translate;
    if !array_is_finite([tx, ty, tz]) {
        return None;
    }
    let dual = [
        0.5 * (tx * qw + ty * qz - tz * qy),
        0.5 * (-tx * qz + ty * qw + tz * qx),
        0.5 * (tx * qy - ty * qx + tz * qw),
        -0.5 * (tx * qx + ty * qy + tz * qz),
    ];
    if !array_is_finite(real) || !array_is_finite(dual) {
        None
    } else {
        Some(DualQuat { real, dual })
    }
}

fn from_quat3_and_vector(q3: [f32; 3], translate: [f32; 3]) -> Option<DualQuat> {
    if !array_is_finite(q3) || !array_is_finite(translate) {
        return None;
    }
    let squared = q3[0] * q3[0] + q3[1] * q3[1] + q3[2] * q3[2];
    if !squared.is_finite() {
        return None;
    }
    let remainder = 1.0 - squared;
    let qw = -remainder.max(0.0).sqrt();
    let quat = normalize_quat4([q3[0], q3[1], q3[2], qw])?;
    from_quat_and_vector(quat, translate)
}

fn dualquat_multiply(dq1: DualQuat, dq2: DualQuat) -> Option<DualQuat> {
    let tq1 = quat_multiply(dq1.real, dq2.dual);
    let tq2 = quat_multiply(dq1.dual, dq2.real);
    let real = quat_multiply(dq1.real, dq2.real);
    let dual = [
        tq1[0] + tq2[0],
        tq1[1] + tq2[1],
        tq1[2] + tq2[2],
        tq1[3] + tq2[3],
    ];
    if !array_is_finite(real) || !array_is_finite(dual) {
        None
    } else {
        Some(DualQuat { real, dual })
    }
}

fn dualquat_invert(mut dq: DualQuat) -> Option<DualQuat> {
    dq.real = [-dq.real[0], -dq.real[1], -dq.real[2], dq.real[3]];
    dq.dual = [-dq.dual[0], -dq.dual[1], -dq.dual[2], dq.dual[3]];

    let scale = 2.0
        * (dq.real[0] * dq.dual[0]
            + dq.real[1] * dq.dual[1]
            + dq.real[2] * dq.dual[2]
            + dq.real[3] * dq.dual[3]);
    if !scale.is_finite() {
        return None;
    }
    for index in 0..4 {
        dq.dual[index] -= dq.real[index] * scale;
    }
    if !array_is_finite(dq.real) || !array_is_finite(dq.dual) {
        None
    } else {
        Some(dq)
    }
}

fn normalize_real_quat(mut dq: DualQuat) -> Option<DualQuat> {
    let length = dq.real[0] * dq.real[0]
        + dq.real[1] * dq.real[1]
        + dq.real[2] * dq.real[2]
        + dq.real[3] * dq.real[3];
    if !length.is_finite() || length <= 1e-8 {
        return None;
    }
    let inverse_length = 1.0 / length.sqrt();
    for value in &mut dq.real {
        *value *= inverse_length;
    }
    if !array_is_finite(dq.real) {
        None
    } else {
        Some(dq)
    }
}

fn dualquat_normalize(mut dq: DualQuat) -> Option<DualQuat> {
    let length = dq.real[0] * dq.real[0]
        + dq.real[1] * dq.real[1]
        + dq.real[2] * dq.real[2]
        + dq.real[3] * dq.real[3];
    if !length.is_finite() || length <= 1e-8 {
        return None;
    }
    let inverse_length = 1.0 / length.sqrt();
    for value in &mut dq.real {
        *value *= inverse_length;
    }
    for value in &mut dq.dual {
        *value *= inverse_length;
    }
    if !array_is_finite(dq.real) || !array_is_finite(dq.dual) {
        None
    } else {
        Some(dq)
    }
}

fn dualquat_lerp(old: DualQuat, current: DualQuat, fraction: f32) -> Option<DualQuat> {
    let real_dot = old.real[0] * current.real[0]
        + old.real[1] * current.real[1]
        + old.real[2] * current.real[2]
        + old.real[3] * current.real[3];
    let sign_scale = if real_dot < 0.0 { -fraction } else { fraction };
    let old_scale = 1.0 - fraction;
    let mut result = DualQuat {
        real: [0.0; 4],
        dual: [0.0; 4],
    };
    for index in 0..4 {
        result.real[index] = old.real[index] * old_scale + current.real[index] * sign_scale;
        result.dual[index] = old.dual[index] * old_scale + current.dual[index] * sign_scale;
    }
    if !array_is_finite(result.real) || !array_is_finite(result.dual) {
        return None;
    }
    normalize_real_quat(result)
}

fn matrix_to_quat(matrix: [f32; 9]) -> Option<[f32; 4]> {
    let trace = matrix[0] + matrix[4] + matrix[8];
    let mut quat;
    if trace > 0.00001 {
        let mut scale = (trace + 1.0).sqrt();
        quat = [0.0; 4];
        quat[3] = scale * 0.5;
        scale = 0.5 / scale;
        quat[0] = (matrix[7] - matrix[5]) * scale;
        quat[1] = (matrix[2] - matrix[6]) * scale;
        quat[2] = (matrix[3] - matrix[1]) * scale;
    } else {
        let mut index = 0;
        if matrix[4] > matrix[index * 3 + index] {
            index = 1;
        }
        if matrix[8] > matrix[index * 3 + index] {
            index = 2;
        }
        let next = (index + 1) % 3;
        let following = (index + 2) % 3;
        let mut scale = (matrix[index * 3 + index]
            - matrix[next * 3 + next]
            - matrix[following * 3 + following]
            + 1.0)
            .sqrt();

        quat = [0.0; 4];
        quat[index] = scale * 0.5;
        if scale != 0.0 {
            scale = 0.5 / scale;
        }
        quat[next] = (matrix[next * 3 + index] + matrix[index * 3 + next]) * scale;
        quat[following] = (matrix[following * 3 + index] + matrix[index * 3 + following]) * scale;
        quat[3] = (matrix[following * 3 + next] - matrix[next * 3 + following]) * scale;
    }
    normalize_quat4(quat)
}

fn rotator_dualquat(angles: [f32; 3]) -> Option<DualQuat> {
    if !array_is_finite(angles) {
        return None;
    }
    let degrees_to_radians = std::f32::consts::PI / 180.0;
    let pitch = degrees_to_radians * -angles[1];
    let yaw = degrees_to_radians * -angles[0];
    let roll = degrees_to_radians * -angles[2];
    let (sin_yaw, cos_yaw) = yaw.sin_cos();
    let (sin_pitch, cos_pitch) = pitch.sin_cos();
    let (sin_roll, cos_roll) = if roll != 0.0 {
        roll.sin_cos()
    } else {
        (0.0, 1.0)
    };

    let forward = [cos_pitch * cos_yaw, cos_pitch * sin_yaw, -sin_pitch];
    let right_t = sin_roll * sin_pitch;
    let right = [
        -right_t * cos_yaw - cos_roll * -sin_yaw,
        -right_t * sin_yaw - cos_roll * cos_yaw,
        -sin_roll * cos_pitch,
    ];
    let up_t = cos_roll * sin_pitch;
    let up = [
        up_t * cos_yaw - sin_roll * -sin_yaw,
        up_t * sin_yaw - sin_roll * cos_yaw,
        cos_roll * cos_pitch,
    ];

    let axis = [
        forward[0], forward[1], forward[2], -right[0], -right[1], -right[2], up[0], up[1], up[2],
    ];
    let real = matrix_to_quat(axis)?;
    from_quat_and_vector(real, [0.0, 0.0, 0.0])
}

fn decode_frame(model: &IqmModel, frame: Option<&Vec<u16>>) -> Result<Vec<DualQuat>, IqmError> {
    let mut decoded = Vec::with_capacity(model.joints.len());
    let mut frame_cursor = 0usize;
    for (pose_index, pose) in model.poses.iter().enumerate() {
        if pose.mask & !0x3ff != 0 {
            return Err(IqmError::BadCount("pose mask"));
        }
        if !array_is_finite(pose.channel_offset) || !array_is_finite(pose.channel_scale) {
            return Err(IqmError::BadFloat("pose channel"));
        }

        let mut channels = pose.channel_offset;
        if let Some(frame) = frame {
            for channel_index in 0..10 {
                if pose.mask & (1u32 << channel_index) != 0 {
                    let raw = frame
                        .get(frame_cursor)
                        .copied()
                        .ok_or(IqmError::Truncated("frame channel"))?;
                    frame_cursor += 1;
                    channels[channel_index] = pose.channel_offset[channel_index]
                        + f32::from(raw) * pose.channel_scale[channel_index];
                    if !channels[channel_index].is_finite() {
                        return Err(IqmError::BadFloat("pose channel"));
                    }
                }
            }
        }

        let translate = [channels[0], channels[1], channels[2]];
        let quaternion = normalize_quaternion([channels[3], channels[4], channels[5], channels[6]])
            .ok_or(IqmError::BadFloat("pose quaternion"))?;
        decoded.push(
            from_quat_and_vector(quaternion, translate)
                .ok_or(IqmError::BadFloat("pose dual quaternion"))?,
        );
        let joint = model
            .joints
            .get(pose_index)
            .ok_or(IqmError::BadCount("pose"))?;
        if pose.parent != joint.parent {
            return Err(IqmError::BadParent("pose"));
        }
    }
    if let Some(frame) = frame
        && frame_cursor != frame.len()
    {
        return Err(IqmError::BadCount("frame channel"));
    }
    Ok(decoded)
}

fn validate_hierarchy(model: &IqmModel) -> Result<(), IqmError> {
    if model.joints.len() != model.poses.len() {
        return Err(IqmError::BadCount("pose"));
    }
    for (joint_index, joint) in model.joints.iter().enumerate() {
        if !array_is_finite(joint.translate)
            || !array_is_finite(joint.rotate)
            || !array_is_finite(joint.scale)
        {
            return Err(IqmError::BadFloat("joint"));
        }
        if joint.parent < -1 || (joint.parent >= 0 && joint.parent as usize >= joint_index) {
            return Err(IqmError::BadParent("joint"));
        }
        let pose = &model.poses[joint_index];
        if pose.parent < -1 || (pose.parent >= 0 && pose.parent as usize >= joint_index) {
            return Err(IqmError::BadParent("pose"));
        }
        if pose.parent != joint.parent {
            return Err(IqmError::BadParent("pose"));
        }
    }
    Ok(())
}

fn inverse_bind_transforms(model: &IqmModel) -> Result<Vec<DualQuat>, IqmError> {
    let mut bind_world = Vec::with_capacity(model.joints.len());
    for joint in &model.joints {
        let local = from_quat3_and_vector(
            [joint.rotate[0], joint.rotate[1], joint.rotate[2]],
            joint.translate,
        )
        .ok_or(IqmError::BadFloat("joint dual quaternion"))?;
        let world = if joint.parent >= 0 {
            let parent = joint.parent as usize;
            dualquat_multiply(
                *bind_world.get(parent).ok_or(IqmError::BadParent("joint"))?,
                local,
            )
            .ok_or(IqmError::BadFloat("joint dual quaternion"))?
        } else {
            local
        };
        bind_world.push(world);
    }

    let mut inverse = Vec::with_capacity(bind_world.len());
    for bind in bind_world {
        inverse.push(dualquat_invert(bind).ok_or(IqmError::BadFloat("inverse bind transform"))?);
    }
    Ok(inverse)
}

fn validate_sample(sample: IqmFrameSample, frame_count: usize) -> Result<IqmFrameSample, IqmError> {
    if !sample.fraction.is_finite() || !(0.0..=1.0).contains(&sample.fraction) {
        return Err(IqmError::BadFloat("interpolation fraction"));
    }
    if sample.old_frame >= frame_count || sample.frame >= frame_count {
        return Err(IqmError::BadIndex("frame"));
    }
    Ok(sample)
}

fn transformed_position(dq: DualQuat, point: Vec3) -> Option<Vec3> {
    let real = Vec3::new(dq.real[0], dq.real[1], dq.real[2]);
    let dual = Vec3::new(dq.dual[0], dq.dual[1], dq.dual[2]);
    let first = real.cross(real.cross(point) + point * dq.real[3] + dual);
    let translation = dual * dq.real[3] - real * dq.dual[3];
    Some(point + (first + translation) * 2.0)
}

fn transformed_normal(dq: DualQuat, normal: Vec3) -> Option<Vec3> {
    let real = Vec3::new(dq.real[0], dq.real[1], dq.real[2]);
    let result = normal + real.cross(real.cross(normal) + normal * dq.real[3]) * 2.0;
    if !array_is_finite(result.to_array()) {
        None
    } else {
        Some(result)
    }
}

fn include_bound(
    have_bound: &mut bool,
    mins: &mut Vec3,
    maxs: &mut Vec3,
    bounds_mins: Vec3,
    bounds_maxs: Vec3,
) {
    if !*have_bound {
        *mins = bounds_mins;
        *maxs = bounds_maxs;
        *have_bound = true;
    } else {
        *mins = mins.min(bounds_mins);
        *maxs = maxs.max(bounds_maxs);
    }
}

fn bounds_from_geometry(mins: Vec3, maxs: Vec3) -> IqmBounds {
    let dx = maxs.x - mins.x;
    let dy = maxs.y - mins.y;
    let dz = maxs.z - mins.z;
    IqmBounds {
        mins,
        maxs,
        xy_radius: (dx * dx + dy * dy).sqrt().max(0.0) * 0.5,
        radius: (dx * dx + dy * dy + dz * dz).sqrt().max(0.0) * 0.5,
    }
}

fn blend_skin_dq(relative: &[DualQuat], vertex: &super::IqmVertex) -> Option<DualQuat> {
    let mut raw_weights = [0.0f32; 4];
    let mut weight_sum = 0.0f32;
    for (weight, target) in vertex.blend_weights.iter().zip(raw_weights.iter_mut()) {
        if !weight.is_finite() || *weight < 0.0 {
            return None;
        }
        *target = *weight;
        weight_sum += *weight;
    }
    if !weight_sum.is_finite() || weight_sum <= 1e-8 {
        return None;
    }

    let mut accumulator = DualQuat {
        real: [0.0; 4],
        dual: [0.0; 4],
    };
    let mut influence_count = 0usize;
    for slot in 0..4 {
        let weight = raw_weights[slot] / weight_sum;
        if weight <= 0.0 {
            continue;
        }
        let joint = vertex.blend_indices[slot] as usize;
        let dq = *relative.get(joint)?;
        if influence_count == 0 {
            for index in 0..4 {
                accumulator.real[index] = dq.real[index] * weight;
                accumulator.dual[index] = dq.dual[index] * weight;
            }
        } else {
            let dot = dq.real[0] * accumulator.real[0]
                + dq.real[1] * accumulator.real[1]
                + dq.real[2] * accumulator.real[2]
                + dq.real[3] * accumulator.real[3];
            let sign = if dot >= 0.0 { 1.0 } else { -1.0 };
            let scaled_weight = sign * weight;
            for index in 0..4 {
                accumulator.real[index] += dq.real[index] * scaled_weight;
                accumulator.dual[index] += dq.dual[index] * scaled_weight;
            }
        }
        influence_count += 1;
    }
    if influence_count == 0 {
        return None;
    }
    dualquat_normalize(accumulator)
}

/// Immutable per-rig decoded IQM pose frames and inverse bind transforms.
#[derive(Clone, Debug)]
pub struct IqmAnimationRig {
    model: Arc<IqmModel>,
    decoded_frames: Arc<Vec<Vec<DualQuat>>>,
    inverse_bind: Arc<Vec<DualQuat>>,
    frame_count: usize,
}

impl IqmAnimationRig {
    pub fn new(model: Arc<IqmModel>) -> Result<Self, IqmError> {
        validate_hierarchy(&model)?;

        let expected_channels = model
            .poses
            .iter()
            .map(|pose| pose.mask.count_ones() as usize)
            .sum::<usize>();
        let inverse_bind = inverse_bind_transforms(&model)?;

        let decoded_frames = if model.frames.is_empty() {
            vec![decode_frame(&model, None)?]
        } else {
            let frame_channels = usize::try_from(model.frame_channels)
                .map_err(|_| IqmError::BadCount("frame channel"))?;
            if frame_channels != expected_channels {
                return Err(IqmError::BadCount("frame channel"));
            }
            let mut frames = Vec::with_capacity(model.frames.len());
            for frame in &model.frames {
                if frame.len() < frame_channels {
                    return Err(IqmError::Truncated("frame channel"));
                }
                if frame.len() > frame_channels {
                    return Err(IqmError::BadCount("frame channel"));
                }
                frames.push(decode_frame(&model, Some(frame))?);
            }
            frames
        };

        let frame_count = decoded_frames.len();
        Ok(Self {
            model,
            decoded_frames: Arc::new(decoded_frames),
            inverse_bind: Arc::new(inverse_bind),
            frame_count,
        })
    }

    pub fn bake(
        &self,
        lower: IqmFrameSample,
        upper: IqmFrameSample,
        upper_root: Option<usize>,
        rotations: &[IqmBoneRotation],
    ) -> Result<BakedIqmModel, IqmError> {
        let lower = validate_sample(lower, self.frame_count)?;
        let upper = validate_sample(upper, self.frame_count)?;

        if let Some(root) = upper_root
            && root >= self.model.joints.len()
        {
            return Err(IqmError::BadIndex("joint"));
        }

        let joint_count = self.model.joints.len();
        let mut lower_local = Vec::with_capacity(joint_count);
        let lower_old = &self.decoded_frames[lower.old_frame];
        let lower_current = &self.decoded_frames[lower.frame];
        for joint_index in 0..joint_count {
            let pose = if lower.old_frame == lower.frame {
                lower_old[joint_index]
            } else if lower.fraction == 0.0 {
                lower_old[joint_index]
            } else if lower.fraction == 1.0 {
                lower_current[joint_index]
            } else {
                dualquat_lerp(
                    lower_old[joint_index],
                    lower_current[joint_index],
                    lower.fraction,
                )
                .ok_or(IqmError::BadFloat("lower interpolation quaternion"))?
            };
            lower_local.push(pose);
        }

        let mut upper_local = Vec::with_capacity(joint_count);
        let upper_old = &self.decoded_frames[upper.old_frame];
        let upper_current = &self.decoded_frames[upper.frame];
        for joint_index in 0..joint_count {
            let pose = if upper.old_frame == upper.frame {
                upper_old[joint_index]
            } else if upper.fraction == 0.0 {
                upper_old[joint_index]
            } else if upper.fraction == 1.0 {
                upper_current[joint_index]
            } else {
                dualquat_lerp(
                    upper_old[joint_index],
                    upper_current[joint_index],
                    upper.fraction,
                )
                .ok_or(IqmError::BadFloat("upper interpolation quaternion"))?
            };
            upper_local.push(pose);
        }

        match upper_root {
            None => {
                lower_local.copy_from_slice(&upper_local);
            }
            Some(root) => {
                for joint_index in 0..joint_count {
                    let mut ancestor = Some(joint_index);
                    let mut in_subtree = false;
                    while let Some(index) = ancestor {
                        if index == root {
                            in_subtree = true;
                            break;
                        }
                        let parent = self.model.joints[index].parent;
                        if parent < 0 {
                            break;
                        }
                        ancestor = Some(parent as usize);
                    }
                    if in_subtree {
                        lower_local[joint_index] = upper_local[joint_index];
                    }
                }
            }
        }

        for rotation in rotations {
            if rotation.joint >= joint_count {
                return Err(IqmError::BadIndex("joint"));
            }
            let rotator =
                rotator_dualquat(rotation.angles).ok_or(IqmError::BadFloat("rotator angle"))?;
            let multiplied = dualquat_multiply(rotator, lower_local[rotation.joint])
                .ok_or(IqmError::BadFloat("rotator dual quaternion"))?;
            lower_local[rotation.joint] = multiplied;
        }

        let mut mounted = Vec::with_capacity(joint_count);
        for joint_index in 0..joint_count {
            let world = if self.model.joints[joint_index].parent >= 0 {
                let parent = self.model.joints[joint_index].parent as usize;
                dualquat_multiply(
                    *mounted.get(parent).ok_or(IqmError::BadParent("joint"))?,
                    lower_local[joint_index],
                )
                .ok_or(IqmError::BadFloat("mounted dual quaternion"))?
            } else {
                lower_local[joint_index]
            };
            mounted.push(world);
        }

        let mut relative = Vec::with_capacity(joint_count);
        for joint_index in 0..joint_count {
            let multiplied =
                dualquat_multiply(mounted[joint_index], self.inverse_bind[joint_index])
                    .ok_or(IqmError::BadFloat("relative dual quaternion"))?;
            relative.push(
                dualquat_normalize(multiplied)
                    .ok_or(IqmError::BadFloat("relative dual quaternion"))?,
            );
        }

        let mut baked_positions = Vec::with_capacity(self.model.vertices.len());
        let mut baked_normals = Vec::with_capacity(self.model.vertices.len());
        for vertex in &self.model.vertices {
            if joint_count == 0 {
                baked_positions.push(vertex.position);
                baked_normals.push(vertex.normal);
                continue;
            }

            for blend_index in vertex.blend_indices {
                if blend_index as usize >= joint_count {
                    return Err(IqmError::BadIndex("blend"));
                }
            }
            let mut weight_sum = 0.0f32;
            for weight in vertex.blend_weights {
                if !weight.is_finite() {
                    return Err(IqmError::BadFloat("blend weight"));
                }
                if weight < 0.0 {
                    return Err(IqmError::BadFloat("blend weight"));
                }
                weight_sum += weight;
            }
            if !weight_sum.is_finite() || weight_sum <= 1e-8 {
                return Err(IqmError::BadFloat("blend weight sum"));
            }

            let dq = blend_skin_dq(&relative, vertex)
                .ok_or(IqmError::BadFloat("skinned dual quaternion"))?;
            let position = transformed_position(dq, vertex.position)
                .ok_or(IqmError::BadFloat("baked vertex"))?;
            let mut normal =
                transformed_normal(dq, vertex.normal).ok_or(IqmError::BadFloat("baked normal"))?;
            if !array_is_finite(position.to_array()) || !array_is_finite(normal.to_array()) {
                return Err(IqmError::BadFloat("baked vertex"));
            }
            let normal_length_squared = normal.dot(normal);
            if normal_length_squared.is_finite() && normal_length_squared > 1e-12 {
                normal = normal.normalized();
            } else {
                return Err(IqmError::BadFloat("baked normal"));
            }
            if !normal.to_array().iter().all(|value| value.is_finite()) {
                return Err(IqmError::BadFloat("baked normal"));
            }
            if !position.to_array().iter().all(|value| value.is_finite()) {
                return Err(IqmError::BadFloat("baked vertex"));
            }
            baked_positions.push(position);
            baked_normals.push(normal);
        }

        let mut surfaces = Vec::with_capacity(self.model.meshes.len());
        for mesh in &self.model.meshes {
            let first = mesh.first_vertex as usize;
            let count = mesh.num_vertices as usize;
            let last = first
                .checked_add(count)
                .ok_or(IqmError::BadCount("mesh vertex"))?;
            if last > self.model.vertices.len() || count == 0 {
                return Err(IqmError::BadIndex("mesh vertex"));
            }

            let positions = baked_positions
                .get(first..last)
                .ok_or(IqmError::BadIndex("mesh vertex"))?
                .to_vec();
            let normals = baked_normals
                .get(first..last)
                .ok_or(IqmError::BadIndex("mesh normal"))?
                .to_vec();
            let uvs = self
                .model
                .vertices
                .get(first..last)
                .ok_or(IqmError::BadIndex("mesh uv"))?
                .iter()
                .map(|vertex| vertex.uv)
                .collect::<Vec<_>>();

            let triangle_first = mesh.first_triangle as usize;
            let triangle_count = mesh.num_triangles as usize;
            let triangle_last = triangle_first
                .checked_add(triangle_count)
                .ok_or(IqmError::BadCount("mesh triangle"))?;
            let mut triangles = Vec::with_capacity(triangle_count);
            for triangle in self
                .model
                .triangles
                .get(triangle_first..triangle_last)
                .ok_or(IqmError::BadIndex("mesh triangle"))?
            {
                let mut local = [0u32; 3];
                for (target, global) in local.iter_mut().zip(triangle.iter()) {
                    let global_index = *global as usize;
                    if global_index < first || global_index >= last {
                        return Err(IqmError::BadIndex("mesh triangle"));
                    }
                    *target = (global_index - first) as u32;
                }
                triangles.push(local);
            }

            surfaces.push(IqmBakedSurface {
                name: mesh.name.clone(),
                material: mesh.material.clone(),
                positions,
                normals,
                uvs,
                triangles,
            });
        }

        let mut have_bound = false;
        let mut mins = Vec3::ZERO;
        let mut maxs = Vec3::ZERO;
        for position in &baked_positions {
            include_bound(&mut have_bound, &mut mins, &mut maxs, *position, *position);
        }

        let relevant_frames = [lower.old_frame, lower.frame, upper.old_frame, upper.frame];
        let mut have_frame_bound_union = false;
        let mut frame_bound_union_mins = Vec3::ZERO;
        let mut frame_bound_union_maxs = Vec3::ZERO;
        let mut uniform_frame_bound: Option<IqmBounds> = None;
        for frame_index in relevant_frames {
            if let Some(frame_bounds) = self.model.frame_bounds.get(frame_index) {
                if !array_is_finite(frame_bounds.mins.to_array())
                    || !array_is_finite(frame_bounds.maxs.to_array())
                    || !frame_bounds.xy_radius.is_finite()
                    || !frame_bounds.radius.is_finite()
                    || frame_bounds.xy_radius < 0.0
                    || frame_bounds.radius < 0.0
                    || frame_bounds.maxs.x < frame_bounds.mins.x
                    || frame_bounds.maxs.y < frame_bounds.mins.y
                    || frame_bounds.maxs.z < frame_bounds.mins.z
                {
                    return Err(IqmError::BadFloat("bounds"));
                }
                if !have_frame_bound_union {
                    frame_bound_union_mins = frame_bounds.mins;
                    frame_bound_union_maxs = frame_bounds.maxs;
                    uniform_frame_bound = Some(frame_bounds.clone());
                    have_frame_bound_union = true;
                } else {
                    frame_bound_union_mins = frame_bound_union_mins.min(frame_bounds.mins);
                    frame_bound_union_maxs = frame_bound_union_maxs.max(frame_bounds.maxs);
                    if let Some(uniform) = uniform_frame_bound.as_ref()
                        && (uniform.mins != frame_bounds.mins
                            || uniform.maxs != frame_bounds.maxs
                            || uniform.xy_radius != frame_bounds.xy_radius
                            || uniform.radius != frame_bounds.radius)
                    {
                        uniform_frame_bound = None;
                    }
                }
                include_bound(
                    &mut have_bound,
                    &mut mins,
                    &mut maxs,
                    frame_bounds.mins,
                    frame_bounds.maxs,
                );
            }
        }

        let bounds = if have_bound {
            if have_frame_bound_union
                && mins == frame_bound_union_mins
                && maxs == frame_bound_union_maxs
                && let Some(uniform) = uniform_frame_bound
            {
                IqmBounds {
                    mins,
                    maxs,
                    xy_radius: uniform.xy_radius,
                    radius: uniform.radius,
                }
            } else {
                bounds_from_geometry(mins, maxs)
            }
        } else {
            IqmBounds {
                mins: Vec3::ZERO,
                maxs: Vec3::ZERO,
                xy_radius: 0.0,
                radius: 0.0,
            }
        };

        Ok(BakedIqmModel { surfaces, bounds })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::iqm::{IqmAnimation, IqmJoint, IqmMesh, IqmPose, IqmVertex};

    fn identity_joint(parent: i32, scale: [f32; 3]) -> IqmJoint {
        IqmJoint {
            name: String::new(),
            parent,
            translate: [0.0, 0.0, 0.0],
            rotate: [0.0, 0.0, 0.0, 1.0],
            scale,
        }
    }

    fn pose(parent: i32, translate: [f32; 3]) -> IqmPose {
        let mut channels = [0.0f32; 10];
        channels[..3].copy_from_slice(&translate);
        channels[6] = 1.0;
        channels[7..].copy_from_slice(&[1.0, 1.0, 1.0]);
        IqmPose {
            parent,
            mask: 0,
            channel_offset: channels,
            channel_scale: [1.0; 10],
        }
    }

    fn vertex(position: Vec3, joint: u32, weight: f32) -> IqmVertex {
        IqmVertex {
            position,
            normal: Vec3::Z,
            uv: [0.0, 0.0],
            blend_indices: [joint, 0, 0, 0],
            blend_weights: [weight, 0.0, 0.0, 0.0],
        }
    }

    fn model(
        joints: Vec<IqmJoint>,
        poses: Vec<IqmPose>,
        vertices: Vec<IqmVertex>,
        frames: Vec<Vec<u16>>,
        frame_channels: u32,
    ) -> IqmModel {
        let vertex_count = vertices.len() as u32;
        let triangle = if vertex_count >= 3 {
            [[0, 1, 2]]
        } else {
            [[0, 0, 0]]
        };
        IqmModel {
            name: String::new(),
            meshes: vec![IqmMesh {
                name: "mesh".into(),
                material: "material".into(),
                first_vertex: 0,
                num_vertices: vertex_count,
                first_triangle: 0,
                num_triangles: 1,
            }],
            vertices,
            triangles: triangle.to_vec(),
            joints,
            poses,
            animations: Vec::<IqmAnimation>::new(),
            frames,
            frame_channels,
            frame_bounds: Vec::new(),
        }
    }

    fn sample(frame: usize, fraction: f32) -> IqmFrameSample {
        IqmFrameSample {
            old_frame: frame,
            frame,
            fraction,
        }
    }

    #[test]
    fn animation_rig_mounts_a_multi_joint_hierarchy() {
        let joints = vec![
            identity_joint(-1, [1.0, 1.0, 1.0]),
            identity_joint(0, [1.0, 1.0, 1.0]),
            identity_joint(1, [1.0, 1.0, 1.0]),
        ];
        let poses = vec![
            pose(-1, [10.0, 0.0, 0.0]),
            pose(0, [5.0, 0.0, 0.0]),
            pose(1, [2.0, 0.0, 0.0]),
        ];
        let model = model(
            joints,
            poses,
            vec![vertex(Vec3::ZERO, 2, 1.0)],
            Vec::new(),
            0,
        );
        let rig = IqmAnimationRig::new(Arc::new(model)).unwrap();
        let baked = rig.bake(sample(0, 1.0), sample(0, 1.0), None, &[]).unwrap();
        assert_eq!(baked.surfaces[0].positions[0], Vec3::new(17.0, 0.0, 0.0));
    }

    #[test]
    fn animation_dual_quaternion_shortest_path_uses_sign_correction() {
        let identity = DualQuat::identity();
        let opposite = DualQuat {
            real: [0.0, 0.0, 0.0, -1.0],
            dual: [0.0, 0.0, 0.0, 0.0],
        };
        let midpoint = dualquat_lerp(identity, opposite, 0.5).unwrap();
        assert!((midpoint.real[3] - 1.0).abs() < 1e-6);
        assert_eq!(midpoint.real[0], 0.0);
        assert_eq!(midpoint.real[1], 0.0);
        assert_eq!(midpoint.real[2], 0.0);
    }

    #[test]
    fn animation_weighted_dual_quaternion_skinning_blends_positions() {
        let joints = vec![
            identity_joint(-1, [1.0, 1.0, 1.0]),
            identity_joint(0, [1.0, 1.0, 1.0]),
        ];
        let poses = vec![pose(-1, [0.0, 0.0, 0.0]), pose(0, [10.0, 0.0, 0.0])];
        let mut two_joint_vertex = vertex(Vec3::ZERO, 0, 0.25);
        two_joint_vertex.blend_indices = [0, 1, 0, 0];
        two_joint_vertex.blend_weights = [0.25, 0.75, 0.0, 0.0];
        let model = model(joints, poses, vec![two_joint_vertex], Vec::new(), 0);
        let rig = IqmAnimationRig::new(Arc::new(model)).unwrap();
        let baked = rig.bake(sample(0, 1.0), sample(0, 1.0), None, &[]).unwrap();
        assert!(
            (baked.surfaces[0].positions[0].x - 7.5).abs() < 1e-5,
            "blended position was {:?}",
            baked.surfaces[0].positions[0]
        );
        assert_eq!(baked.surfaces[0].normals[0], Vec3::Z);
    }

    #[test]
    fn animation_mixed_rotations_use_dual_quaternion_skinning() {
        let joints = vec![identity_joint(-1, [1.0; 3]), identity_joint(0, [1.0; 3])];
        let mut rotated = pose(0, [0.0; 3]);
        rotated.channel_offset[3..7].copy_from_slice(&[0.0, 0.0, 1.0, 0.0]);
        let mut influenced = vertex(Vec3::X, 0, 0.5);
        influenced.blend_indices = [0, 1, 0, 0];
        influenced.blend_weights = [0.5, 0.5, 0.0, 0.0];
        let model = model(
            joints,
            vec![pose(-1, [0.0; 3]), rotated],
            vec![influenced],
            Vec::new(),
            0,
        );
        let rig = IqmAnimationRig::new(Arc::new(model)).unwrap();
        let result = rig.bake(sample(0, 1.0), sample(0, 1.0), None, &[]).unwrap();
        let position = result.surfaces[0].positions[0];
        assert!(position.x.abs() < 1e-5);
        assert!((position.y.abs() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn animation_upper_subtree_override_replaces_lower_descendants() {
        let joints = vec![
            identity_joint(-1, [1.0, 1.0, 1.0]),
            identity_joint(0, [1.0, 1.0, 1.0]),
            identity_joint(1, [1.0, 1.0, 1.0]),
        ];
        let mut poses = vec![pose(-1, [0.0, 0.0, 0.0]); 3];
        poses[1].parent = 0;
        poses[2].parent = 1;
        for pose in &mut poses {
            pose.mask = 1;
        }
        let vertices = vec![
            vertex(Vec3::ZERO, 0, 1.0),
            vertex(Vec3::ZERO, 1, 1.0),
            vertex(Vec3::ZERO, 2, 1.0),
        ];
        let mut model = model(
            joints,
            poses,
            vertices,
            vec![vec![0, 1, 2], vec![10, 10, 10]],
            3,
        );
        model.frame_bounds = Vec::new();
        let rig = IqmAnimationRig::new(Arc::new(model)).unwrap();
        let lower = IqmFrameSample {
            old_frame: 0,
            frame: 0,
            fraction: 1.0,
        };
        let upper = IqmFrameSample {
            old_frame: 1,
            frame: 1,
            fraction: 1.0,
        };
        let baked = rig.bake(lower, upper, Some(1), &[]).unwrap();
        assert_eq!(baked.surfaces[0].positions[0], Vec3::ZERO);
        assert_eq!(baked.surfaces[0].positions[1], Vec3::new(10.0, 0.0, 0.0));
        assert_eq!(baked.surfaces[0].positions[2], Vec3::new(20.0, 0.0, 0.0));
    }

    #[test]
    fn animation_ignores_joint_and_pose_iqm_scale() {
        let joint = IqmJoint {
            name: String::new(),
            parent: -1,
            translate: [0.0, 0.0, 0.0],
            rotate: [0.0, 0.0, 0.0, 1.0],
            scale: [2.0, 3.0, 4.0],
        };
        let mut joint_pose = pose(-1, [5.0, 0.0, 0.0]);
        joint_pose.channel_offset[7..].copy_from_slice(&[2.0, 3.0, 4.0]);
        let model = model(
            vec![joint],
            vec![joint_pose],
            vec![vertex(Vec3::ZERO, 0, 1.0)],
            Vec::new(),
            0,
        );
        let rig = IqmAnimationRig::new(Arc::new(model)).unwrap();
        let baked = rig.bake(sample(0, 1.0), sample(0, 1.0), None, &[]).unwrap();
        assert_eq!(baked.surfaces[0].positions[0], Vec3::new(5.0, 0.0, 0.0));
    }

    #[test]
    fn animation_rig_rejects_invalid_input() {
        let invalid_model = model(
            vec![identity_joint(-1, [1.0, 1.0, 1.0])],
            vec![pose(-1, [0.0, 0.0, 0.0])],
            vec![vertex(Vec3::ZERO, 0, 1.0)],
            Vec::new(),
            0,
        );
        let rig = IqmAnimationRig::new(Arc::new(invalid_model)).unwrap();

        assert_eq!(
            rig.bake(
                IqmFrameSample {
                    old_frame: 9,
                    frame: 9,
                    fraction: 1.0,
                },
                sample(0, 1.0),
                None,
                &[],
            )
            .unwrap_err(),
            IqmError::BadIndex("frame")
        );
        assert_eq!(
            rig.bake(sample(0, 1.1), sample(0, 1.0), None, &[])
                .unwrap_err(),
            IqmError::BadFloat("interpolation fraction")
        );
        assert_eq!(
            rig.bake(sample(0, 1.0), sample(0, 1.0), Some(9), &[])
                .unwrap_err(),
            IqmError::BadIndex("joint")
        );
        assert_eq!(
            rig.bake(
                sample(0, 1.0),
                sample(0, 1.0),
                None,
                &[IqmBoneRotation {
                    joint: 9,
                    angles: [0.0, 0.0, 0.0],
                }],
            )
            .unwrap_err(),
            IqmError::BadIndex("joint")
        );
        assert_eq!(
            rig.bake(
                sample(0, 1.0),
                sample(0, 1.0),
                None,
                &[IqmBoneRotation {
                    joint: 0,
                    angles: [f32::NAN, 0.0, 0.0],
                }],
            )
            .unwrap_err(),
            IqmError::BadFloat("rotator angle")
        );

        let mut bad_vertex_model = model(
            vec![identity_joint(-1, [1.0, 1.0, 1.0])],
            vec![pose(-1, [0.0, 0.0, 0.0])],
            vec![vertex(Vec3::ZERO, 0, 1.0)],
            Vec::new(),
            0,
        );
        bad_vertex_model.vertices[0].blend_indices = [99, 0, 0, 0];
        let bad_vertex_rig = IqmAnimationRig::new(Arc::new(bad_vertex_model)).unwrap();
        assert_eq!(
            bad_vertex_rig
                .bake(sample(0, 1.0), sample(0, 1.0), None, &[])
                .unwrap_err(),
            IqmError::BadIndex("blend")
        );

        let mismatch = model(
            vec![identity_joint(-1, [1.0, 1.0, 1.0])],
            vec![pose(-1, [0.0, 0.0, 0.0])],
            vec![vertex(Vec3::ZERO, 0, 1.0)],
            vec![vec![]],
            1,
        );
        assert_eq!(
            IqmAnimationRig::new(Arc::new(mismatch)).unwrap_err(),
            IqmError::BadCount("frame channel")
        );
    }
}
