import * as UI from '@objectstack/spec/ui';

/**
 * Product Views
 */
const productViews: UI.View = {
  // A views container is registered under the object it binds to: `object`
  // is its identity, so it declares no `name` or `label` of its own. The
  // label people see is the list view's, below.
  object: 'order_lab_product',
  list: {
    label: 'All Products',
    type: 'grid',
    columns: [
      { field: 'name' },
      { field: 'sku' },
      { field: 'category' },
      { field: 'unit_price' },
      { field: 'lead_time_days' },
    ],
    sort: [{ field: 'name', order: 'asc' }],
    pagination: { pageSize: 25 },
  },
};

export default productViews;
