//! Табличная 3D-сцена внутри CLIP_STUDIO_3D_DATA2.
//! Индексы и длины проверяются до обращения к данным чужого файла.

use glam::{Quat, Vec2, Vec3};
use paint_3d::model::{Mesh, Model, Node, Prim, MAX_TRIANGLES, MAX_VERTICES};
use std::{collections::HashMap, error::Error};

type Res<T> = Result<T, Box<dyn Error>>;
const NONE: u32 = u32::MAX;
const BEGIN: &[u8] = b"\x0b\0\0\0table_begin";
const END: &[u8] = b"\x09\0\0\0table_end";

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }
    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }
    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .ok_or("переполнение длины 3D-таблицы CLIP")?;
        let part = self
            .bytes
            .get(self.at..end)
            .ok_or("неполная 3D-таблица CLIP")?;
        self.at = end;
        Ok(part)
    }
    fn u32(&mut self) -> Res<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn f32(&mut self) -> Res<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn f64(&mut self) -> Res<f64> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn count(&mut self, min_bytes: usize) -> Res<usize> {
        let n = usize::try_from(self.u32()?)?;
        if n > self.remaining() / min_bytes.max(1) {
            return Err("слишком большой массив 3D-модели CLIP".into());
        }
        Ok(n)
    }
    fn index(&mut self) -> Res<usize> {
        Ok(usize::try_from(self.u32()?)?)
    }
    fn vec3(&mut self) -> Res<Vec3> {
        let v = Vec3::new(self.f32()?, self.f32()?, self.f32()?);
        if !v.is_finite() {
            return Err("неконечная координата 3D-модели CLIP".into());
        }
        Ok(v)
    }
    fn vec2(&mut self) -> Res<Vec2> {
        let v = Vec2::new(self.f32()?, self.f32()?);
        if !v.is_finite() {
            return Err("неконечная развёртка 3D-модели CLIP".into());
        }
        Ok(v)
    }
    fn finish(&self) -> Res<()> {
        if self.at != self.bytes.len() {
            return Err("лишние байты в 3D-таблице CLIP".into());
        }
        Ok(())
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn tables(bytes: &[u8]) -> Res<HashMap<String, &[u8]>> {
    let mut result = HashMap::new();
    let mut at = 0;
    while at < bytes.len() {
        let mut descriptor = Reader::new(&bytes[at..]);
        let name_len = descriptor.count(1)?;
        if name_len == 0 || name_len > 80 {
            return Err("неверное имя 3D-таблицы CLIP".into());
        }
        let name = std::str::from_utf8(descriptor.take(name_len)?)?.to_owned();
        let from = at + descriptor.at;
        let begin = from + find(&bytes[from..], BEGIN).ok_or("нет начала 3D-таблицы CLIP")?;
        if begin - from > 4096 {
            return Err("слишком длинная схема 3D-таблицы CLIP".into());
        }
        let data_start = begin + BEGIN.len();
        let end =
            data_start + find(&bytes[data_start..], END).ok_or("нет конца 3D-таблицы CLIP")?;
        if result.insert(name, &bytes[data_start..end]).is_some() {
            return Err("повторное имя 3D-таблицы CLIP".into());
        }
        at = end + END.len();
    }
    Ok(result)
}

fn table<'a>(all: &'a HashMap<String, &'a [u8]>, name: &str) -> Res<&'a [u8]> {
    all.get(name)
        .copied()
        .ok_or_else(|| format!("в CLIP нет 3D-таблицы {name}").into())
}

#[derive(Clone)]
struct Named {
    value: String,
    uuid: [u8; 16],
}

fn read_names(data: &[u8]) -> Res<Vec<Named>> {
    let mut r = Reader::new(data);
    let n = r.count(36)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        if (r.u32()?, r.u32()?) != (2, 0) {
            return Err("неизвестный вид имени 3D CLIP".into());
        }
        let len = r.count(1)?;
        let native = std::str::from_utf8(r.take(len)?)?;
        if r.u32()? != 1 {
            return Err("неизвестный вид строки 3D CLIP".into());
        }
        let len = r.count(1)?;
        let translated = std::str::from_utf8(r.take(len)?)?;
        let uuid = r.take(16)?.try_into()?;
        let value = if translated.is_empty() {
            native
        } else {
            translated
        };
        out.push(Named {
            value: value.replace(['\n', '\r'], " "),
            uuid,
        });
    }
    r.finish()?;
    Ok(out)
}

#[derive(Clone, Copy)]
struct Location {
    t: Vec3,
    r: Quat,
}

fn read_locations(data: &[u8]) -> Res<Vec<Location>> {
    let mut r = Reader::new(data);
    let n = r.count(56)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Vec3::new(r.f64()? as f32, r.f64()? as f32, r.f64()? as f32);
        let w = r.f64()? as f32;
        let x = r.f64()? as f32;
        let y = r.f64()? as f32;
        let z = r.f64()? as f32;
        let rotation = Quat::from_xyzw(x, y, z, w);
        if !t.is_finite() || !rotation.is_finite() || rotation.length_squared() < 1e-12 {
            return Err("неконечное положение 3D-модели CLIP".into());
        }
        out.push(Location {
            t,
            r: rotation.normalize(),
        });
    }
    r.finish()?;
    Ok(out)
}

struct SourceNode {
    name: usize,
    parent: usize,
    location: usize,
    scale: Vec3,
}

fn read_nodes(data: &[u8]) -> Res<Vec<SourceNode>> {
    let mut r = Reader::new(data);
    let n = r.count(36)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let name = r.index()?;
        let parent = r.index()?;
        let location = r.index()?;
        let scale = Vec3::new(r.f64()? as f32, r.f64()? as f32, r.f64()? as f32);
        if !scale.is_finite() {
            return Err("неконечный масштаб 3D-модели CLIP".into());
        }
        out.push(SourceNode {
            name,
            parent,
            location,
            scale,
        });
    }
    r.finish()?;
    Ok(out)
}

fn read_vec3_arrays(data: &[u8]) -> Res<Vec<Vec<Vec3>>> {
    let mut r = Reader::new(data);
    let n = r.count(4)?;
    let mut out = Vec::with_capacity(n);
    let mut total = 0usize;
    for _ in 0..n {
        let count = r.count(12)?;
        total = total
            .checked_add(count)
            .ok_or("слишком много вершин CLIP")?;
        if total > MAX_VERTICES {
            return Err("слишком много вершин CLIP".into());
        }
        let mut v = Vec::with_capacity(count);
        for _ in 0..count {
            v.push(r.vec3()?);
        }
        out.push(v);
    }
    r.finish()?;
    Ok(out)
}

fn read_vec2_arrays(data: &[u8]) -> Res<Vec<Vec<Vec2>>> {
    let mut r = Reader::new(data);
    let n = r.count(4)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let count = r.count(8)?;
        if count > MAX_VERTICES {
            return Err("слишком много UV-точек CLIP".into());
        }
        let mut v = Vec::with_capacity(count);
        for _ in 0..count {
            v.push(r.vec2()?);
        }
        out.push(v);
    }
    r.finish()?;
    Ok(out)
}

fn read_u32_arrays(data: &[u8]) -> Res<Vec<Vec<u32>>> {
    let mut r = Reader::new(data);
    let n = r.count(4)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let count = r.count(4)?;
        if count > MAX_TRIANGLES {
            return Err("слишком много индексов CLIP".into());
        }
        let mut v = Vec::with_capacity(count);
        for _ in 0..count {
            v.push(r.u32()?);
        }
        out.push(v);
    }
    r.finish()?;
    Ok(out)
}

fn read_fixed<const N: usize>(data: &[u8]) -> Res<Vec<[u32; N]>> {
    let mut r = Reader::new(data);
    let n = r.count(4 * N)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mut row = [0; N];
        for slot in &mut row {
            *slot = r.u32()?;
        }
        out.push(row);
    }
    r.finish()?;
    Ok(out)
}

fn read_faces(data: &[u8]) -> Res<Vec<Vec<u32>>> {
    let mut r = Reader::new(data);
    let n = r.count(16)?;
    if n > MAX_TRIANGLES {
        return Err("слишком много граней CLIP".into());
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let count = r.count(4)?;
        if !(3..=64).contains(&count) {
            return Err("неверное число углов грани CLIP".into());
        }
        let mut face = Vec::with_capacity(count);
        for _ in 0..count {
            face.push(r.u32()?);
        }
        out.push(face);
    }
    r.finish()?;
    Ok(out)
}

struct Material {
    color: [f32; 4],
}

fn read_materials(data: &[u8]) -> Res<Vec<Material>> {
    let mut r = Reader::new(data);
    let n = r.count(64)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let _name = r.u32()?;
        for _ in 0..3 {
            r.f32()?;
        } // ambient
        let rgb = [r.f32()?, r.f32()?, r.f32()?];
        for _ in 0..6 {
            r.f32()?;
        } // specular, emission
        let opacity = r.f32()?;
        r.f32()?;
        r.f32()?; // shininess, HDR shininess
        for _ in 0..2 {
            let refs = r.count(4)?;
            if refs > 1024 {
                return Err("слишком много текстур CLIP".into());
            }
            r.take(refs * 4)?;
        }
        r.u32()?;
        r.u32()?; // shading model, PBR parameter
        if !rgb.iter().all(|v| v.is_finite()) || !opacity.is_finite() {
            return Err("неконечный материал CLIP".into());
        }
        out.push(Material {
            color: [
                rgb[0].clamp(0.0, 1.0),
                rgb[1].clamp(0.0, 1.0),
                rgb[2].clamp(0.0, 1.0),
                opacity.clamp(0.0, 1.0),
            ],
        });
    }
    r.finish()?;
    Ok(out)
}

struct SourceMesh {
    name: usize,
    node_name: usize,
    location: usize,
    vertex_array: usize,
    face_array: usize,
    materials: Vec<usize>,
}

fn read_meshes(data: &[u8]) -> Res<Vec<SourceMesh>> {
    let mut r = Reader::new(data);
    let n = r.count(24)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let name = r.index()?;
        let node_name = r.index()?;
        let location = r.index()?;
        let vertex_array = r.index()?;
        let face_array = r.index()?;
        let count = r.count(4)?;
        if count > 4096 {
            return Err("слишком много материалов сетки CLIP".into());
        }
        let mut materials = Vec::with_capacity(count);
        for _ in 0..count {
            materials.push(r.index()?);
        }
        out.push(SourceMesh {
            name,
            node_name,
            location,
            vertex_array,
            face_array,
            materials,
        });
    }
    r.finish()?;
    Ok(out)
}

fn catalog_meshes(data: &[u8]) -> Res<Vec<usize>> {
    let mut r = Reader::new(data);
    let n = r.count(8)?;
    let mut out = Vec::new();
    for _ in 0..n {
        r.u32()?; // catalog_data reference
        let count = r.count(4)?;
        if count > MAX_VERTICES {
            return Err("слишком много сеток CLIP".into());
        }
        for _ in 0..count {
            out.push(r.index()?);
        }
    }
    r.finish()?;
    Ok(out)
}

struct Source<'a> {
    names: &'a [Named],
    coords: &'a [Vec<Vec3>],
    normals: &'a [Vec<Vec3>],
    uvs: &'a [Vec<Vec2>],
    uint_arrays: &'a [Vec<u32>],
    vertex_arrays: &'a [[u32; 5]],
    face_data: &'a [Vec<u32>],
    face_arrays: &'a [Vec<u32>],
    face_links: &'a [[u32; 2]],
    materials: &'a [Material],
}

fn index<'a, T>(values: &'a [T], id: usize, what: &str) -> Res<&'a T> {
    values
        .get(id)
        .ok_or_else(|| format!("неверный индекс {what} в 3D CLIP").into())
}

fn build_mesh(src: &Source<'_>, row: &SourceMesh) -> Res<Mesh> {
    let vertex = index(src.vertex_arrays, row.vertex_array, "вершин")?;
    let coord = index(src.coords, vertex[0] as usize, "координат")?;
    let normal = index(src.normals, vertex[1] as usize, "нормалей")?;
    let uv = if vertex[2] == NONE {
        None
    } else {
        Some(index(src.uvs, vertex[2] as usize, "UV")?)
    };
    if coord.len() != normal.len() || uv.is_some_and(|u| u.len() != coord.len()) {
        return Err("разные длины массивов вершин CLIP".into());
    }
    let face_link = index(src.face_links, row.face_array, "граней")?;
    let face_ids = index(src.face_arrays, face_link[0] as usize, "списка граней")?;
    let material_ids = index(src.uint_arrays, face_link[1] as usize, "списка материалов")?;
    if face_ids.len() != material_ids.len() {
        return Err("материалы и грани CLIP не совпадают".into());
    }
    let mut by_material: HashMap<usize, (Prim, HashMap<u32, u32>)> = HashMap::new();
    for (&face_id, &local_material) in face_ids.iter().zip(material_ids) {
        let face = index(src.face_data, face_id as usize, "грани")?;
        let vertices: Vec<u32> = face.iter().copied().filter(|&v| v != NONE).collect();
        if vertices.len() < 3 || vertices.iter().any(|&v| v as usize >= coord.len()) {
            return Err("грань CLIP ссылается на отсутствующую вершину".into());
        }
        let material = *index(&row.materials, local_material as usize, "материала сетки")?;
        let color = index(src.materials, material, "цвета материала")?.color;
        let (prim, remap) = by_material.entry(material).or_insert_with(|| {
            (
                Prim {
                    color,
                    double: true,
                    ..Prim::default()
                },
                HashMap::new(),
            )
        });
        for i in 1..vertices.len() - 1 {
            for source_id in [vertices[0], vertices[i], vertices[i + 1]] {
                let target_id = if let Some(&v) = remap.get(&source_id) {
                    v
                } else {
                    let v = u32::try_from(prim.pos.len())?;
                    let source = source_id as usize;
                    prim.pos.push(coord[source]);
                    prim.nrm.push(normal[source]);
                    if let Some(uv) = uv {
                        prim.uv.push(Vec2::new(uv[source].x, 1.0 - uv[source].y));
                    }
                    remap.insert(source_id, v);
                    v
                };
                prim.idx.push(target_id);
            }
        }
    }
    let name = index(src.names, row.name, "имени сетки")?.value.clone();
    let mut groups: Vec<_> = by_material.into_iter().collect();
    groups.sort_by_key(|(id, _)| *id);
    let prims = groups.into_iter().map(|(_, (prim, _))| prim).collect();
    Ok(Mesh {
        name,
        prims,
        ..Mesh::default()
    })
}

/// Преобразовать проверенные таблицы CLIP в редактируемую 3D-модель GrazySAI.
pub(crate) fn decode(bytes: &[u8]) -> Res<Model> {
    let all = tables(bytes)?;
    let names = read_names(table(&all, "name")?)?;
    let locations = read_locations(table(&all, "location")?)?;
    let source_nodes = read_nodes(table(&all, "node")?)?;
    let coords = read_vec3_arrays(table(&all, "flyweight_data_vector3_array")?)?;
    let normals = &coords;
    let uvs = read_vec2_arrays(table(&all, "flyweight_data_vector2_array")?)?;
    let uint_arrays = read_u32_arrays(table(&all, "flyweight_data_uint32_array")?)?;
    let vertex_arrays = read_fixed::<5>(table(&all, "vertex_array")?)?;
    let face_data = read_faces(table(&all, "face_data")?)?;
    let face_arrays = read_u32_arrays(table(&all, "flyweight_data_face_array")?)?;
    let face_links = read_fixed::<2>(table(&all, "face_array")?)?;
    let materials = read_materials(table(&all, "material")?)?;
    let meshes = read_meshes(table(&all, "mesh")?)?;
    let selected = catalog_meshes(table(&all, "catalog_form")?)?;
    if selected.is_empty() {
        return Err("в 3D-модели CLIP нет сеток".into());
    }
    let source = Source {
        names: &names,
        coords: &coords,
        normals,
        uvs: &uvs,
        uint_arrays: &uint_arrays,
        vertex_arrays: &vertex_arrays,
        face_data: &face_data,
        face_arrays: &face_arrays,
        face_links: &face_links,
        materials: &materials,
    };
    let mut by_uuid = HashMap::new();
    for (i, row) in source_nodes.iter().enumerate() {
        let uuid = index(&names, row.name, "имени узла")?.uuid;
        if uuid != [0; 16] && by_uuid.insert(uuid, i).is_some() {
            return Err("дублирующийся узел 3D-модели CLIP".into());
        }
    }
    let mut model = Model::default();
    for row in &source_nodes {
        let name = index(&names, row.name, "имени узла")?.value.clone();
        let parent_uuid = index(&names, row.parent, "родителя узла")?.uuid;
        let parent = by_uuid.get(&parent_uuid).copied();
        let loc = *index(&locations, row.location, "положения узла")?;
        model.nodes.push(Node {
            name,
            parent,
            children: Vec::new(),
            t: loc.t,
            r: loc.r,
            s: row.scale,
            mesh: None,
            skin: None,
            joint: false,
        });
    }
    for i in 0..source_nodes.len() {
        if let Some(p) = model.nodes[i].parent {
            if p == i {
                return Err("узел 3D-модели CLIP ссылается на себя".into());
            }
            model.nodes[p].children.push(i);
        } else {
            model.roots.push(i);
        }
    }
    let mut visited = vec![false; model.nodes.len()];
    let mut stack = model.roots.clone();
    while let Some(node) = stack.pop() {
        if visited[node] {
            return Err("цикл в дереве 3D-модели CLIP".into());
        }
        visited[node] = true;
        stack.extend(model.nodes[node].children.iter().copied());
    }
    if visited.iter().any(|&v| !v) {
        return Err("цикл в дереве 3D-модели CLIP".into());
    }
    let mut triangle_total = 0usize;
    for mesh_id in selected {
        let row = index(&meshes, mesh_id, "сетки")?;
        let mesh = build_mesh(&source, row)?;
        triangle_total = triangle_total
            .checked_add(mesh.prims.iter().map(|p| p.idx.len() / 3).sum::<usize>())
            .ok_or("слишком много треугольников CLIP")?;
        if triangle_total > MAX_TRIANGLES {
            return Err("слишком много треугольников CLIP".into());
        }
        let parent_uuid = index(&names, row.node_name, "узла сетки")?.uuid;
        let parent = by_uuid.get(&parent_uuid).copied();
        let loc = *index(&locations, row.location, "положения сетки")?;
        let node_id = model.nodes.len();
        let mesh_id = model.meshes.len();
        model.nodes.push(Node {
            name: mesh.name.clone(),
            parent,
            children: Vec::new(),
            t: loc.t,
            r: loc.r,
            s: Vec3::ONE,
            mesh: Some(mesh_id),
            skin: None,
            joint: false,
        });
        if let Some(parent) = parent {
            model.nodes[parent].children.push(node_id);
        } else {
            model.roots.push(node_id);
        }
        model.meshes.push(mesh);
    }
    model.triangles = triangle_total;
    Ok(model)
}
