//! Извлечение и декодирование встроенных 3D-моделей Clip Studio Paint.
//! Для `catalog_object` версии 2 восстанавливаются сетки, материалы и узлы.

use clipfile::ClipFile;
use paint_3d::model::Model;
use std::{error::Error, fs::File, path::Path};

type Res<T> = Result<T, Box<dyn Error>>;
const MAX_MODEL_BYTES: u64 = 128 << 20;
const MAX_TOTAL_MODEL_BYTES: u64 = 256 << 20;

/// Одна встроенная модель с проверенным внешним блоком и заголовком.
pub struct EmbeddedModel {
    pub loader_id: i64,
    pub model_type: i64,
    pub revision: u32,
    pub kind: String,
    pub declared_data_len: u32,
    pub payload: Vec<u8>,
}

/// Извлечь все модели холста. Не выполняет код из файла и не меняет исходник.
pub fn read_models(path: &Path) -> Res<Vec<EmbeddedModel>> {
    let mut clip = ClipFile::open(File::open(path)?)?;
    let database = clip.open_database()?;
    if database.schema().table("Canvas3DModelLoader").is_none() {
        return Ok(Vec::new());
    }
    let rows = {
        let mut stmt = database.connection().prepare(
            "SELECT MainId, ModelType, ModelData FROM Canvas3DModelLoader ORDER BY MainId",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    if rows.len() > 128 {
        return Err("слишком много встроенных 3D-моделей CLIP".into());
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut total_bytes = 0u64;
    for (loader_id, model_type, identifier) in rows {
        let body = if identifier.starts_with(b"\x14\0\0\0CLIP_STUDIO_3D_DATA2") {
            identifier
        } else {
            let object = clip
                .resolve_external_object(&database, &identifier)?
                .ok_or_else(|| format!("3D-модель {loader_id}: внешний блок не найден"))?;
            clip.read_external_body(&object, MAX_MODEL_BYTES)?
        };
        total_bytes = total_bytes
            .checked_add(u64::try_from(body.len())?)
            .ok_or("слишком много 3D-данных CLIP")?;
        if total_bytes > MAX_TOTAL_MODEL_BYTES {
            return Err("слишком много 3D-данных CLIP".into());
        }
        out.push(parse_body(loader_id, model_type, &body)?);
    }
    Ok(out)
}

/// Разобрать сетки, материалы и иерархию 3D-моделей, встроенных в `.clip`.
pub fn load_models(path: &Path) -> Res<Vec<Model>> {
    read_models(path)?
        .into_iter()
        .map(|embedded| {
            if embedded.kind != "catalog_object" || embedded.revision != 2 {
                return Err(format!(
                    "неподдерживаемая 3D-модель CLIP: {} v{}",
                    embedded.kind, embedded.revision
                )
                .into());
            }
            let tables =
                crate::clip_3d_cipher::inflate(&embedded.payload, embedded.declared_data_len)?;
            crate::clip_3d_mesh::decode(&tables)
        })
        .collect()
}

/// Все 3D-объекты документа как одна сцена для конвертера и слоя GrazySAI.
pub fn load_model(path: &Path) -> Res<Model> {
    let models = load_models(path)?;
    if models.is_empty() {
        return Err("в .clip нет встроенной 3D-модели".into());
    }
    let mut scene = Model::default();
    for mut model in models {
        let node_offset = scene.nodes.len();
        let mesh_offset = scene.meshes.len();
        let skin_offset = scene.skins.len();
        let image_offset = scene.images.len();
        for node in &mut model.nodes {
            node.parent = node.parent.map(|n| n + node_offset);
            for child in &mut node.children {
                *child += node_offset;
            }
            node.mesh = node.mesh.map(|n| n + mesh_offset);
            node.skin = node.skin.map(|n| n + skin_offset);
        }
        for mesh in &mut model.meshes {
            for prim in &mut mesh.prims {
                prim.tex = prim.tex.map(|n| n + image_offset);
            }
        }
        for skin in &mut model.skins {
            for joint in &mut skin.joints {
                *joint += node_offset;
            }
        }
        scene
            .roots
            .extend(model.roots.into_iter().map(|n| n + node_offset));
        scene.nodes.extend(model.nodes);
        scene.meshes.extend(model.meshes);
        scene.skins.extend(model.skins);
        scene.images.extend(model.images);
        scene.triangles = scene
            .triangles
            .checked_add(model.triangles)
            .ok_or("слишком много треугольников CLIP")?;
        if scene.triangles > paint_3d::model::MAX_TRIANGLES {
            return Err("слишком много треугольников CLIP".into());
        }
    }
    Ok(scene)
}

fn parse_body(loader_id: i64, model_type: i64, bytes: &[u8]) -> Res<EmbeddedModel> {
    let u32_at = |at: usize| -> Res<u32> {
        Ok(u32::from_le_bytes(
            bytes
                .get(at..at + 4)
                .ok_or("неполный заголовок 3D CLIP")?
                .try_into()?,
        ))
    };
    let magic_len = usize::try_from(u32_at(0)?)?;
    if magic_len != 20 || bytes.get(4..24) != Some(b"CLIP_STUDIO_3D_DATA2") {
        return Err("неизвестный формат встроенной 3D-модели CLIP".into());
    }
    let kind_len = usize::try_from(u32_at(24)?)?;
    let kind_end = 28usize
        .checked_add(kind_len)
        .ok_or("переполнение длины 3D-заголовка")?;
    let kind =
        std::str::from_utf8(bytes.get(28..kind_end).ok_or("неполный тип 3D-блока")?)?.to_owned();
    let revision_at = kind_end
        .checked_add(16)
        .ok_or("переполнение 3D-заголовка")?;
    let revision = u32_at(revision_at)?;
    let declared_data_len = u32_at(revision_at + 4)?;
    let payload_len = usize::try_from(u32_at(revision_at + 8)?)?;
    let payload_start = revision_at + 12;
    let payload_end = payload_start
        .checked_add(payload_len)
        .ok_or("переполнение длины 3D-данных")?;
    if payload_end != bytes.len() || u64::try_from(payload_len)? > MAX_MODEL_BYTES {
        return Err("длина 3D-данных CLIP не совпадает с контейнером".into());
    }
    Ok(EmbeddedModel {
        loader_id,
        model_type,
        revision,
        kind,
        declared_data_len,
        payload: bytes[payload_start..].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "set CLIP_SAMPLE to a locally available .clip with a 3D model"]
    fn sample_has_embedded_model() {
        let path = std::env::var_os("CLIP_SAMPLE").expect("CLIP_SAMPLE");
        let models = read_models(Path::new(&path)).expect("embedded 3D models");
        assert!(!models.is_empty());
        for model in models {
            assert!(!model.payload.is_empty());
            println!(
                "loader {}: {}, revision {}, {} bytes",
                model.loader_id,
                model.kind,
                model.revision,
                model.payload.len()
            );
        }
    }

    #[test]
    #[ignore = "set CLIP_SAMPLE to a locally available .clip with a 3D model"]
    fn sample_decodes_meshes() {
        let path = std::env::var_os("CLIP_SAMPLE").expect("CLIP_SAMPLE");
        let models = load_models(Path::new(&path)).expect("decoded 3D models");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].meshes.len(), 31);
        assert_eq!(models[0].triangles, 154_944);
        let glb = paint_3d::export::glb(&models[0]).expect("GLB export");
        let glb_model = paint_3d::model::load(&[("sample.glb".into(), glb)]).expect("GLB reload");
        assert_eq!(glb_model.triangles, 154_944);
        let (obj, mtl, textures) = paint_3d::export::obj(&models[0], "sample").expect("OBJ export");
        let mut files = vec![
            ("sample.obj".into(), obj.into_bytes()),
            ("sample.mtl".into(), mtl.into_bytes()),
        ];
        files.extend(textures);
        let obj_model = paint_3d::model::load(&files).expect("OBJ reload");
        assert_eq!(obj_model.triangles, 154_944);
    }
}
