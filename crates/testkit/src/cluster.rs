use crate::{CorrosionBinary, CorrosionNode, NodeOptions, TestkitError};

/// `n` nodes on loopback; nodes 1..n bootstrap to node 0.
pub struct CorrosionCluster {
    pub nodes: Vec<CorrosionNode>,
}

impl CorrosionCluster {
    pub async fn start(
        n: usize,
        bin: &CorrosionBinary,
        base: NodeOptions,
    ) -> Result<CorrosionCluster, TestkitError> {
        let first = CorrosionNode::start(bin, base.clone()).await?;
        let seed = first.gossip_addr();
        let mut nodes = vec![first];
        for _ in 1..n {
            let opts = NodeOptions {
                bootstrap: vec![seed],
                ..base.clone()
            };
            nodes.push(CorrosionNode::start(bin, opts).await?);
        }
        Ok(CorrosionCluster { nodes })
    }
}
