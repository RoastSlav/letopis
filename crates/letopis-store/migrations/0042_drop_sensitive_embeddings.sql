-- Removes the embeddings of sensitive items; they are recomputed if an item is lowered.

DELETE FROM embeddings e USING items i
 WHERE e.item_id = i.id AND i.sensitivity <> 'normal';
