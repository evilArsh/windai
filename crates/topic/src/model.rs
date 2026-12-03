// Capability

// /// 一次模型请求的入口
// #[derive(Clone)]
// pub struct Capability {
//     pub name: String,
//     pub description: String,
//     pub model: Model,
// }

// impl Capability {
//     fn tool(&self) -> Tool {
//         let mut input = Content::input_schema();
//         input.insert("minItems".into(), Value::from(1));
//         Tool {
//             name: self.name.clone(),
//             description: self.description.clone(),
//             input: Some(input),
//             mode: true,
//             fork: true,
//             approval: true,
//         }
//     }
// }