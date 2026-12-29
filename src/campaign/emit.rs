use super::{plan::Slot, Goal};
use crate::backend::{self, json_escape, BackendOptions};
use crate::{engine::Scenario, ir::Model, PssError, PssResult};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

#[derive(Default)]
pub(super) struct Suite {
    cases: Vec<String>,
    missing: Vec<String>,
    native: String,
    loaders: String,
    widths: BTreeSet<usize>,
}

fn goal_json(g: &Goal) -> String {
    let pairs = g
        .iter()
        .map(|(k, v)| format!("\"{}\":{v}", json_escape(k)))
        .collect::<Vec<_>>();
    format!("{{{}}}", pairs.join(","))
}

// These names are copied into both C and SV string literals.
fn name(s: &str) -> PssResult<&str> {
    if s.bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"_.:[]".contains(&c))
    {
        Ok(s)
    } else {
        Err(PssError::plain(format!("unsupported target name {s:?}")))
    }
}

impl Suite {
    pub fn add(
        &mut self,
        model: &Model,
        sc: &Scenario,
        slots: &[Slot],
        seed: u64,
        goal: &Goal,
        skew: i64,
        natural: bool,
    ) -> PssResult<()> {
        let id = self.cases.len();
        let json = backend::get("json")
            .unwrap()
            .emit(model, sc, &BackendOptions::default())?;
        let origin = if natural { "sample" } else { "directed" };
        let mut launch = vec![];
        let sv = &mut self.loaders;
        let c = &mut self.native;
        writeln!(sv, "    function void load_{id}();\n      satya_request t;").unwrap();
        writeln!(
            c,
            "  {{ {id}, UINT64_C({seed}), {skew}, {}, (const satya_step[]){{",
            sc.steps.len()
        )
        .unwrap();
        for (st, &slot) in sc.steps.iter().zip(slots) {
            let (lane, width, delay) = (slot.lane, slot.width, slot.delay(skew));
            if width > 1 {
                self.widths.insert(width);
            }
            let (i, group, a, comp) = (st.index, st.group, name(&st.action)?, name(&st.component)?);
            launch.push(format!(
                r#"{{"lane":{lane},"width":{width},"delay_us":{delay}}}"#
            ));
            writeln!(sv,"      t = new(); t.case_id={id}; t.step_id={i}; t.group_id={group};\n      t.lane={lane}; t.width={width}; t.delay_us={delay}; t.action=\"{a}\"; t.component_path=\"{comp}\";").unwrap();
            writeln!(
                c,
                "    {{ {i}, {group}, {lane}, {width}, {delay}, \"{a}\", \"{comp}\","
            )
            .unwrap();
            if st.fields.is_empty() {
                c.push_str("      0, NULL,\n");
            } else {
                writeln!(c, "      {}, (const satya_field[]){{", st.fields.len()).unwrap();
                for (key, v) in &st.fields {
                    let key = name(key)?;
                    let lit = if *v == i64::MIN {
                        "INT64_MIN".into()
                    } else {
                        format!("{v}LL")
                    };
                    writeln!(c, "        {{\"{key}\", {lit}}},").unwrap();
                    writeln!(sv, "      t.fields[\"{key}\"]=64'sh{:016x};", *v as u64).unwrap();
                }
                c.push_str("      },\n");
            }
            if st.claims.is_empty() {
                c.push_str("      0, NULL },\n");
            } else {
                writeln!(c, "      {}, (const satya_claim[]){{", st.claims.len()).unwrap();
                for claim in &st.claims {
                    let (r, n, x) = (
                        name(&claim.resource)?,
                        claim.instance,
                        claim.exclusive as u8,
                    );
                    writeln!(c, "        {{\"{r}\", {n}, {x}}},").unwrap();
                    writeln!(sv, "      t.claims[\"{r}\"]={n}; t.exclusive[\"{r}\"]={x};").unwrap();
                }
                c.push_str("      } },\n");
            }
            sv.push_str("      steps.push_back(t);\n");
        }
        c.push_str("  } },\n");
        sv.push_str("    endfunction\n");
        let points = sc
            .coverage
            .iter()
            .map(|p| {
                let samples = p
                    .values
                    .iter()
                    .map(|(v, hits)| format!(r#""{}":{hits}"#, json_escape(v)))
                    .collect::<Vec<_>>();
                format!(r#""{}":{{{}}}"#, json_escape(&p.name), samples.join(","))
            })
            .collect::<Vec<_>>();
        self.cases.push(format!(
            r#"{{"id":{id},"origin":"{origin}","seed":{seed},"goal":{},"skew_us":{skew},"launch":[{}],"model_samples":{{{}}},"scenario":{}}}"#,
            goal_json(goal),launch.join(","),points.join(","),json.trim()
        ));
        Ok(())
    }

    pub fn miss(&mut self, g: &Goal, skew: i64, why: &str) {
        self.missing.push(format!(
            r#"{{"goal":{},"skew_us":{skew},"reason":"{}"}}"#,
            goal_json(g),
            json_escape(why)
        ));
    }

    fn uvm(&self) -> String {
        let mut forks = String::new();
        for &n in &self.widths {
            writeln!(forks, "          {n}: fork").unwrap();
            for i in 0..n {
                writeln!(forks, "            send_lane(first,stop,{i});").unwrap();
            }
            forks.push_str("          join\n");
        }
        let cases = (0..self.cases.len())
            .map(|i| format!("        {i}: load_{i}();"))
            .collect::<Vec<_>>()
            .join("\n");
        include_str!("uvm.svh")
            .replace("// SATYA_LOADERS", &self.loaders)
            .replace("// SATYA_CASES", &cases)
            .replace("// SATYA_FORKS", &forks)
    }

    pub fn save(&self, out: &Path, root: &str) -> PssResult<()> {
        let (count, miss) = (self.cases.len(), self.missing.len());
        let json=format!("{{\n  \"schema\":\"satya-campaign-1\",\"root\":\"{}\",\"planned\":{count},\"requested\":{},\n  \"cases\":[{}],\n  \"unfilled\":[{}]\n}}\n",
            json_escape(root),count+miss,self.cases.join(",\n"),self.missing.join(",\n"));
        let io = |e| PssError::plain(format!("{}: {e}", out.display()));
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p).map_err(io)?;
        }
        std::fs::create_dir(out).map_err(io)?;
        if count > 0 {
            std::fs::write(
                out.join("satya_campaign.h"),
                include_str!("satya_campaign.h"),
            )
            .map_err(io)?;
            std::fs::write(
                out.join("campaign.c"),
                include_str!("runtime.c").replace("/* SATYA_CASES */", &self.native),
            )
            .map_err(io)?;
            std::fs::write(out.join("campaign.sv"), self.uvm()).map_err(io)?;
        }
        std::fs::write(
            out.join("coverage.py"),
            include_str!("../../tools/campaign_coverage.py"),
        )
        .map_err(io)?;
        std::fs::write(out.join("manifest.json"), json).map_err(io)?;
        println!("{}: {count} planned, {miss} unfilled", out.display());
        if miss > 0 {
            return Err(PssError::plain(format!(
                "bounded search left goals open; see manifest.json: {}",
                self.missing[0]
            )));
        }
        Ok(())
    }
}
