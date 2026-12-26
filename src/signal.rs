use crate::{Action, LIMIT, Receipt, Shoreline, Visitor};

/// Inclusive, axis-aligned collision proxy. Both corners use centimetres.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub min: [i32; 3],
    pub max: [i32; 3],
}

impl Bounds {
    pub fn contains(self, point: [i32; 3]) -> bool {
        (0..3).all(|i| (self.min[i]..=self.max[i]).contains(&point[i]))
    }
}

/// A read-only view derived from a placed signal, independent of visual detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalView {
    pub placement: Receipt,
    pub current: Receipt,
    pub can_toggle: bool,
}

impl Shoreline {
    pub fn signal(&self, visitor: Visitor) -> Option<SignalView> {
        Some(SignalView {
            placement: self.placement()?,
            current: self.current()?,
            can_toggle: visitor.permits(Action::Toggle) && self.history.len() < LIMIT,
        })
    }
}

impl SignalView {
    pub const ID: &'static str = "dock/signal";
    /// Right-handed world frame, Y up, Z forward.
    pub const COLLISION: Bounds = Bounds {
        min: [80, 0, 270],
        max: [120, 150, 330],
    };

    /// Local Unreal adapter. Reversing X swaps the two extrema on the right axis.
    pub fn unreal_collision() -> Bounds {
        let Bounds { min, max } = Self::COLLISION;
        Bounds {
            min: [min[2], -max[0], min[1]],
            max: [max[2], -min[0], max[1]],
        }
    }

    /// Only fixed labels, integers and booleans enter this fixture schema.
    pub fn json(self) -> String {
        let Bounds {
            min: [x0, y0, z0],
            max: [x1, y1, z1],
        } = Self::COLLISION;
        let actions = if self.can_toggle {
            r#"["toggle"]"#
        } else {
            "[]"
        };
        let role = |visitor| match visitor {
            Visitor::Builder => "builder",
            Visitor::Operator => "operator",
            Visitor::Observer => "observer",
        };
        format!(
            concat!(
                r#"{{"schema":1,"id":"{}","revision":{},"lit":{},"placed_by":"{}","#,
                r#""last_author":"{}","last_operation":"{}","actions":{},"#,
                r#""bounds_cm":{{"min":[{},{},{}],"max":[{},{},{}]}}}}"#
            ),
            Self::ID,
            self.current.revision,
            self.current.lit,
            role(self.placement.author),
            role(self.current.author),
            self.current.edit.id,
            actions,
            x0,
            y0,
            z0,
            x1,
            y1,
            z1
        )
    }
}
