//! Java 26.3 End gateway world-generation feature.
use anyhow::{Context, Result, ensure};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EndGatewayBlock {
    Air,
    Bedrock,
    Gateway,
}

/// The caller applies flag-3 writes and resolves the current block entity.
pub trait EndGatewayWorld {
    fn write_gateway_block(&mut self, pos: [i32; 3], block: EndGatewayBlock) -> Result<bool>;
    /// Java queries and updates the block entity even if the block write failed.
    fn configure_gateway_exit(&mut self, pos: [i32; 3], exit: [i32; 3], exact: bool) -> Result<()>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndGatewayFeature {
    pub exit: Option<[i32; 3]>,
    pub exact: bool,
}

impl EndGatewayFeature {
    pub fn decode(value: &Value) -> Result<Self> {
        let exact = value
            .get("exact")
            .and_then(Value::as_bool)
            .context("missing gateway exact flag")?;
        let exit = value
            .get("exit")
            .map(|value| -> Result<[i32; 3]> {
                let values = value.as_array().context("invalid gateway exit")?;
                ensure!(values.len() == 3, "invalid gateway exit length");
                let coordinate = |index: usize| -> Result<i32> {
                    values[index]
                        .as_i64()
                        .map(|number| number as i32)
                        .or_else(|| values[index].as_u64().map(|number| number as i32))
                        .context("unsupported gateway exit coordinate")
                };
                Ok([coordinate(0)?, coordinate(1)?, coordinate(2)?])
            })
            .transpose()?;
        Ok(Self { exit, exact })
    }

    /// A gateway feature consumes no random values and reports success even
    /// when the world refuses its writes.
    pub fn place(&self, world: &mut impl EndGatewayWorld, origin: [i32; 3]) -> Result<bool> {
        for (axis, distance) in [(0, 1), (1, 2), (2, 1)] {
            ensure!(
                origin[axis].checked_sub(distance).is_some()
                    && origin[axis].checked_add(distance).is_some(),
                "gateway coordinates overflow"
            );
        }
        // BlockPos.betweenClosed advances X, then Y, then Z.
        for z in -1_i32..=1 {
            for y in -2_i32..=2 {
                for x in -1_i32..=1 {
                    let pos = [origin[0] + x, origin[1] + y, origin[2] + z];
                    let block = if x == 0 && y == 0 && z == 0 {
                        EndGatewayBlock::Gateway
                    } else if y == 0 {
                        EndGatewayBlock::Air
                    } else if y.abs() == 2 && x == 0 && z == 0 {
                        EndGatewayBlock::Bedrock
                    } else if (x != 0 && z != 0) || y.abs() == 2 {
                        EndGatewayBlock::Air
                    } else {
                        EndGatewayBlock::Bedrock
                    };
                    world.write_gateway_block(pos, block)?;
                    if block == EndGatewayBlock::Gateway {
                        if let Some(exit) = self.exit {
                            world.configure_gateway_exit(pos, exit, self.exact)?;
                        }
                    }
                }
            }
        }
        Ok(true)
    }
}
